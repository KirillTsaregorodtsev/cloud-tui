use crate::app::{
    DetailKey, Kind, NamedId, NetworkDetail, Project, Resource, ResourceDetails, VolumeDetail,
};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION},
    redirect::Policy,
    Url,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    io::Read,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PAGE_SIZE: usize = 100;
const MAX_BODY: u64 = 8 * 1024 * 1024;
const MAX_LOGS: usize = 10;

#[derive(Clone)]
pub struct Api {
    base: Url,
    key: HeaderValue,
    client: Client,
    logs: Arc<Mutex<VecDeque<RequestLog>>>,
    unexpected_status: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub struct RequestLog {
    pub time_utc: String,
    pub uri: String,
    pub status: Option<u16>,
    pub outcome: String,
    pub elapsed_ms: u128,
    pub request_id: Option<String>,
}

pub(crate) struct InventoryPage {
    pub rows: Vec<Resource>,
    pub complete: bool,
}

#[derive(Debug)]
pub(crate) struct RequestError {
    pub message: String,
    pub status: Option<u16>,
}

impl From<String> for RequestError {
    fn from(message: String) -> Self {
        Self {
            message,
            status: None,
        }
    }
}

fn utc_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(default)]
    count: Option<usize>,
    results: Vec<T>,
}

#[derive(Deserialize)]
struct ProjectRow {
    id: u64,
    client_id: Option<u64>,
    name: String,
}

#[derive(Deserialize)]
struct RegionRow {
    id: u64,
    keystone_name: Option<String>,
}

#[derive(Deserialize)]
struct ResourceRow {
    id: String,
    name: Option<String>,
    region_id: Option<u64>,
    created_at: Option<String>,
    status: Option<String>,
    interfaces: Option<Vec<Interface>>,
    tags: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct Interface {
    network_id: Option<String>,
    network_name: Option<String>,
    ip_assignments: Option<Vec<InterfaceIp>>,
}
#[derive(Deserialize)]
struct InterfaceIp {
    ip_address: String,
    subnet_id: Option<String>,
    floating_ip: Option<FloatingIp>,
}

#[derive(Deserialize)]
struct FloatingIp {
    ip_address: String,
}

#[derive(Deserialize)]
struct DetailsRow {
    #[serde(flatten)]
    resource: ResourceRow,
    flavor_name: Option<String>,
    updated_at: Option<String>,
    image_id: Option<String>,
    image_name: Option<String>,
    boot_volume_id: Option<String>,
    data_volume_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct VolumeRow {
    id: String,
    size: Option<u64>,
    volume_type: Option<String>,
    volume_image_metadata: Option<VolumeImage>,
}

#[derive(Deserialize)]
struct VolumeImage {
    image_id: Option<String>,
    image_name: Option<String>,
}

#[derive(Deserialize)]
struct NamedRow {
    id: String,
    name: Option<String>,
}

#[derive(Default)]
struct StorageDetails {
    volumes: Vec<VolumeDetail>,
    image_id: Option<String>,
    image_name: Option<String>,
    issue: Option<String>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn resource_collection(kind: Kind) -> &'static str {
    match kind {
        Kind::Vm => "instances",
        Kind::BareMetal => "baremetal/servers",
    }
}

#[derive(Deserialize)]
struct Problem {
    request_id: Option<String>,
}

impl Api {
    pub fn new(base: &str, key: &str) -> Result<Self, String> {
        Self::new_inner(base, key, false)
    }

    pub(crate) fn new_inner(base: &str, key: &str, allow_loopback: bool) -> Result<Self, String> {
        let mut base = Url::parse(base).map_err(|_| "Invalid API URL".to_string())?;
        let test_http =
            allow_loopback && base.scheme() == "http" && base.host_str() == Some("127.0.0.1");
        if (base.scheme() != "https" && !test_http)
            || base.host_str().is_none()
            || !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
        {
            return Err("Use an HTTPS API URL without credentials, query, or fragment".into());
        }
        let path = base.path().trim_end_matches('/');
        let path = if path.ends_with("/cloud") {
            format!("{path}/")
        } else {
            format!("{path}/cloud/")
        };
        base.set_path(&path);
        let key = key.trim();
        if key.is_empty() || key.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err("Invalid API key; provide the raw key without the APIKey prefix".into());
        }
        let mut key = HeaderValue::from_str(&format!("APIKey {key}"))
            .map_err(|_| "Invalid API key".to_string())?;
        key.set_sensitive(true);
        let client = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| "Could not initialize HTTPS client".to_string())?;
        Ok(Self {
            base,
            key,
            client,
            logs: Arc::default(),
            unexpected_status: Arc::default(),
        })
    }

    pub(crate) fn begin_batch(&mut self) {
        // Old workers retain the old flag, not the current batch's flag.
        self.unexpected_status = Arc::default();
    }

    pub(crate) fn has_unexpected_status(&self) -> bool {
        self.unexpected_status.load(Ordering::Relaxed)
    }

    pub fn origin(&self) -> String {
        self.base.origin().ascii_serialization()
    }

    pub fn request_logs(&self) -> Vec<RequestLog> {
        self.logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn log_request(
        &self,
        status: Option<u16>,
        outcome: String,
        uri: String,
        elapsed: Duration,
        request_id: Option<String>,
    ) {
        let mut logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        if logs.len() == MAX_LOGS {
            logs.pop_front();
        }
        logs.push_back(RequestLog {
            time_utc: utc_time(SystemTime::now()),
            uri,
            status,
            outcome,
            elapsed_ms: elapsed.as_millis(),
            request_id,
        });
    }

    pub fn projects(&self) -> Result<Vec<Project>, String> {
        Ok(self
            .list("v1/projects", |p: &ProjectRow| p.id)?
            .into_iter()
            .map(|p| Project {
                id: p.id,
                client_id: p.client_id,
                name: label(Some(p.name)),
            })
            .collect())
    }

    pub fn region_names(&self) -> Result<HashMap<u64, String>, String> {
        Ok(self
            .list("v1/regions", |r: &RegionRow| r.id)?
            .into_iter()
            .map(|r| (r.id, label(r.keystone_name)))
            .collect())
    }

    pub fn resources(&self, project_id: u64, kind: Kind) -> Result<Vec<Resource>, String> {
        let suffix = resource_collection(kind);
        let path = format!("v1/projects/{project_id}/{suffix}");
        Ok(self
            .list(&path, |r: &ResourceRow| r.id.clone())?
            .into_iter()
            .map(|r| inventory_row(project_id, kind, r))
            .collect())
    }

    pub(crate) fn inventory_page(
        &self,
        project: u64,
        kind: Kind,
        offset: usize,
    ) -> Result<InventoryPage, String> {
        let path = format!("v1/projects/{project}/{}", resource_collection(kind));
        let mut url = self
            .base
            .join(&path)
            .map_err(|_| "Invalid inventory path".to_string())?;
        url.query_pairs_mut()
            .append_pair("limit", &PAGE_SIZE.to_string())
            .append_pair("offset", &offset.to_string());
        let page: Page<ResourceRow> = serde_json::from_slice(&self.get_bytes(url, true)?)
            .map_err(|_| "Unexpected inventory response".to_string())?;
        let len = page.results.len();
        let complete = len == 0
            || match page.count {
                // Require a plausible total; a full page means continue when count is missing or ambiguous.
                Some(total) if total >= offset + len => offset + len >= total,
                _ => len < PAGE_SIZE,
            };
        Ok(InventoryPage {
            complete,
            rows: page
                .results
                .into_iter()
                .map(|r| inventory_row(project, kind, r))
                .collect(),
        })
    }

    pub(crate) fn resource_details(
        &self,
        key: &DetailKey,
    ) -> Result<ResourceDetails, RequestError> {
        self.fetch_details(key, true)
    }

    pub(crate) fn resource_details_core(
        &self,
        key: &DetailKey,
    ) -> Result<ResourceDetails, RequestError> {
        self.fetch_details(key, false)
    }

    fn fetch_details(
        &self,
        key: &DetailKey,
        enrich: bool,
    ) -> Result<ResourceDetails, RequestError> {
        if !valid_id(&key.id) {
            return Err("Invalid resource ID".to_string().into());
        }
        let path = format!(
            "v1/projects/{}/{}/{}",
            key.project_id,
            resource_collection(key.kind),
            key.id
        );
        let url = self
            .base
            .join(&path)
            .map_err(|_| "Invalid API path".to_string())?;
        let row: DetailsRow = serde_json::from_slice(&self.read_bytes(url, true, None)?)
            .map_err(|_| "Unexpected resource details response".to_string())?;
        if row.resource.id != key.id {
            return Err("API returned details for a different resource"
                .to_string()
                .into());
        }
        let storage = self.storage_details(key, &row, enrich);
        let interfaces = row.resource.interfaces.unwrap_or_default();
        let ports = interfaces.len();
        let (networks, network_issue) = self.network_details(
            key.project_id,
            row.resource.region_id.filter(|_| enrich),
            &interfaces,
        );
        let metadata_error = match (storage.issue, network_issue) {
            (Some(a), Some(b)) => Some(format!("{a} · {b}")),
            (a, b) => a.or(b),
        };
        Ok(ResourceDetails {
            name: label(row.resource.name),
            status: label(row.resource.status.map(|s| s.to_ascii_uppercase())),
            region_id: row.resource.region_id,
            flavor: label(row.flavor_name),
            created_at: label(row.resource.created_at),
            updated_at: label(row.updated_at),
            image_id: label(storage.image_id),
            image_name: label(storage.image_name),
            volumes: storage.volumes,
            networks,
            metadata_error,
            ports,
        })
    }

    fn storage_details(&self, key: &DetailKey, row: &DetailsRow, enrich: bool) -> StorageDetails {
        let mut image_id = row.image_id.clone().filter(|id| valid_id(id));
        let mut image_name = row
            .image_name
            .clone()
            .filter(|name| !name.trim().is_empty());
        if key.kind == Kind::BareMetal {
            return StorageDetails {
                image_id,
                image_name,
                ..StorageDetails::default()
            };
        }

        // Boot role belongs to the instance, not to the volume's bootable flag.
        let boot_id = row.boot_volume_id.as_deref();
        let mut seen = HashSet::new();
        let mut volumes: Vec<_> = boot_id
            .into_iter()
            .chain(row.data_volume_ids.iter().flatten().map(String::as_str))
            .filter(|id| valid_id(id) && seen.insert(*id))
            .map(|id| VolumeDetail {
                id: id.to_owned(),
                boot: Some(id) == boot_id,
                size_gib: None,
                volume_type: label(None),
            })
            .collect();
        let mut issues = Vec::new();
        if let Some(region) = row.resource.region_id.filter(|_| enrich) {
            if !volumes.is_empty() {
                match self.attached_volumes(key, region, seen) {
                    Ok(mut found) => {
                        for volume in &mut volumes {
                            let Some(metadata) = found.remove(&volume.id) else {
                                continue;
                            };
                            volume.size_gib = metadata.size;
                            volume.volume_type = label(metadata.volume_type);
                            if let (true, Some(image)) =
                                (volume.boot, metadata.volume_image_metadata)
                            {
                                if let Some(boot_image_id) =
                                    image.image_id.filter(|id| valid_id(id))
                                {
                                    let id = image_id.get_or_insert_with(|| boot_image_id.clone());
                                    if *id == boot_image_id && image_name.is_none() {
                                        image_name =
                                            image.image_name.filter(|name| !name.trim().is_empty());
                                    }
                                }
                            }
                        }
                    }
                    Err(error) => issues.push(format!("Volume metadata: {error}")),
                }
            }
            if let (Some(id), None) = (&image_id, &image_name) {
                match self.lookup_name("images", key.project_id, region, id, Duration::from_secs(5))
                {
                    Ok(name) => image_name = name,
                    Err(error) => issues.push(format!("Image metadata: {error}")),
                }
            }
        }
        let issue = (!issues.is_empty()).then(|| issues.join(" · "));
        StorageDetails {
            volumes,
            image_id,
            image_name,
            issue,
        }
    }

    fn attached_volumes(
        &self,
        key: &DetailKey,
        region: u64,
        ids: HashSet<&str>,
    ) -> Result<HashMap<String, VolumeRow>, String> {
        const LIMIT: usize = 1000;
        let endpoint = self
            .base
            .join(&format!("v1/volumes/{}/{region}", key.project_id))
            .map_err(|_| "Invalid volume path".to_string())?;
        let mut found = HashMap::new();
        let mut offset = 0;
        let deadline = Instant::now() + Duration::from_secs(5);
        for _ in 0..10 {
            let budget = deadline.saturating_duration_since(Instant::now());
            if budget.is_zero() {
                break;
            }
            let mut url = endpoint.clone();
            url.query_pairs_mut()
                .append_pair("instance_id", &key.id)
                .append_pair("limit", &LIMIT.to_string())
                .append_pair("offset", &offset.to_string());
            let page: Page<VolumeRow> =
                serde_json::from_slice(&self.get_bytes_with_timeout(url, true, Some(budget))?)
                    .map_err(|_| "Unexpected volumes response".to_string())?;
            let len = page.results.len();
            for volume in page.results {
                if ids.contains(volume.id.as_str()) {
                    found.entry(volume.id.clone()).or_insert(volume);
                }
            }
            if found.len() == ids.len() || len < LIMIT {
                break;
            }
            offset += len;
        }
        Ok(found)
    }

    fn network_details(
        &self,
        project: u64,
        region: Option<u64>,
        interfaces: &[Interface],
    ) -> (Vec<NetworkDetail>, Option<String>) {
        let mut networks: Vec<NetworkDetail> = Vec::new();
        for interface in interfaces {
            let network_id = interface.network_id.as_deref().filter(|id| valid_id(id));
            let assignments = interface.ip_assignments.as_deref().unwrap_or_default();
            if network_id.is_none() && assignments.is_empty() {
                continue;
            }
            let index = networks
                .iter()
                .position(|n| n.network.as_ref().map(|id| id.id.as_str()) == network_id)
                .unwrap_or_else(|| {
                    networks.push(NetworkDetail {
                        network: network_id.map(|id| NamedId {
                            id: id.into(),
                            name: None,
                        }),
                        ..NetworkDetail::default()
                    });
                    networks.len() - 1
                });
            let group = &mut networks[index];
            if let Some(network) = &mut group.network {
                if network.name.is_none() {
                    network.name = clean_name(interface.network_name.as_ref());
                }
            }
            for assignment in assignments {
                if let Some(id) = assignment.subnet_id.as_deref().filter(|id| valid_id(id)) {
                    if !group.subnet_ids.iter().any(|known| known == id) {
                        group.subnet_ids.push(id.into());
                    }
                }
                add_ip(&mut group.ips, &assignment.ip_address);
                if let Some(ip) = &assignment.floating_ip {
                    add_ip(&mut group.floating_ips, &ip.ip_address);
                }
            }
        }
        networks.retain(|group| {
            group.network.is_some()
                || !group.subnet_ids.is_empty()
                || !group.ips.is_empty()
                || !group.floating_ips.is_empty()
        });
        let Some(region) = region else {
            return (networks, None);
        };
        // Names are optional and share a bounded lookup budget. Subnet IDs need no lookup.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut issue = None;
        for reference in networks
            .iter_mut()
            .filter_map(|group| group.network.as_mut())
            .filter(|reference| reference.name.is_none())
            .take(12)
        {
            let budget = deadline.saturating_duration_since(Instant::now());
            if budget.is_zero() {
                break;
            }
            match self.lookup_name("networks", project, region, &reference.id, budget) {
                Ok(name) => reference.name = name,
                Err(error) => {
                    issue.get_or_insert_with(|| format!("Network metadata: {error}"));
                }
            }
        }
        (networks, issue)
    }

    fn lookup_name(
        &self,
        collection: &str,
        project: u64,
        region: u64,
        id: &str,
        timeout: Duration,
    ) -> Result<Option<String>, String> {
        let url = self
            .base
            .join(&format!("v1/{collection}/{project}/{region}/{id}"))
            .map_err(|_| "Invalid metadata path".to_string())?;
        let item: NamedRow =
            serde_json::from_slice(&self.get_bytes_with_timeout(url, true, Some(timeout))?)
                .map_err(|_| "Unexpected metadata response".to_string())?;
        if item.id != id {
            return Err("API returned metadata for a different ID".into());
        }
        Ok(clean_name(item.name.as_ref()))
    }

    fn get_bytes(&self, url: Url, require_ok: bool) -> Result<Vec<u8>, String> {
        self.get_bytes_with_timeout(url, require_ok, None)
    }

    fn get_bytes_with_timeout(
        &self,
        url: Url,
        require_ok: bool,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, String> {
        self.read_bytes(url, require_ok, timeout)
            .map_err(|error| error.message)
    }

    fn read_bytes(
        &self,
        url: Url,
        require_ok: bool,
        timeout: Option<Duration>,
    ) -> Result<Vec<u8>, RequestError> {
        // Log the cloud path and query parameters generated by this client.
        let secret = self
            .key
            .to_str()
            .unwrap_or_default()
            .trim_start_matches("APIKey ");
        let path = url.path();
        let path = path
            .find("/cloud/")
            .map_or(path.trim_start_matches('/'), |i| &path[i + 1..]);
        let target = url
            .query()
            .map_or_else(|| path.to_owned(), |q| format!("{path}?{q}"))
            .replace(secret, "[redacted]");
        let started = Instant::now();
        let request = self
            .client
            .get(url)
            .header(AUTHORIZATION, self.key.clone())
            .header("Accept", "application/json");
        let request = match timeout {
            Some(timeout) => request.timeout(timeout),
            None => request,
        };
        let response = request.send().map_err(|e| {
            let error = if e.is_timeout() {
                "Request timed out"
            } else {
                "Could not reach API (network or TLS error)"
            };
            self.log_request(None, error.into(), target.clone(), started.elapsed(), None);
            error.to_string()
        })?;
        let status = response.status();
        if status != reqwest::StatusCode::OK {
            self.unexpected_status.store(true, Ordering::Relaxed);
        }
        let header_id = response
            .headers()
            .get("x-request-id")
            .and_then(|s| s.to_str().ok())
            .map(str::to_owned);
        let mut bytes = Vec::new();
        let read = response.take(MAX_BODY + 1).read_to_end(&mut bytes);
        let id = (!status.is_success())
            .then(|| {
                serde_json::from_slice::<Problem>(&bytes)
                    .ok()
                    .and_then(|e| e.request_id)
            })
            .flatten()
            .or(header_id)
            .filter(|id| {
                !id.is_empty()
                    && id.len() <= 96
                    && !id.contains(secret)
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            });
        let http = format!("HTTP {}", status.as_u16());
        let outcome = match &id {
            Some(id) => format!("{http} · request_id {id}"),
            None => http.clone(),
        };
        self.log_request(Some(status.as_u16()), http, target, started.elapsed(), id);
        if !status.is_success() || (require_ok && status != reqwest::StatusCode::OK) {
            return Err(RequestError {
                message: outcome,
                status: Some(status.as_u16()),
            });
        }
        read.map_err(|_| "Could not read API response".to_string())?;
        if bytes.len() as u64 > MAX_BODY {
            return Err("API response exceeds 8 MiB".to_string().into());
        }
        Ok(bytes)
    }

    fn list<T: DeserializeOwned, Key: Eq + std::hash::Hash>(
        &self,
        path: &str,
        key: impl Fn(&T) -> Key,
    ) -> Result<Vec<T>, String> {
        let endpoint = self
            .base
            .join(path)
            .map_err(|_| "Invalid API path".to_string())?;
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut offset = 0;
        for _ in 0..100 {
            let mut url = endpoint.clone();
            url.query_pairs_mut()
                .append_pair("limit", &PAGE_SIZE.to_string())
                .append_pair("offset", &offset.to_string());
            let bytes = self.get_bytes(url, false)?;
            let page: Page<T> = serde_json::from_slice(&bytes)
                .map_err(|_| "Unexpected API response: expected a results page".to_string())?;
            if page.results.is_empty() {
                return Ok(items);
            }
            offset += page.results.len();
            let before = items.len();
            items.extend(
                page.results
                    .into_iter()
                    .filter(|item| seen.insert(key(item))),
            );
            if items.len() == before {
                return Err("API returned a repeated results page".into());
            }
        }
        Err("API pagination exceeded 100 pages".into())
    }
}

fn add_ip(ips: &mut Vec<String>, raw: &str) {
    if let Ok(ip) = raw.parse::<std::net::IpAddr>() {
        let ip = ip.to_string();
        if ips.len() < 12 && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
}

fn inventory_row(project_id: u64, kind: Kind, r: ResourceRow) -> Resource {
    let ip = r
        .interfaces
        .into_iter()
        .flatten()
        .flat_map(|i| i.ip_assignments.into_iter().flatten())
        .find_map(|a| a.ip_address.parse::<std::net::IpAddr>().ok())
        .map(|a| a.to_string());
    Resource {
        kind,
        project_id,
        name: label(r.name).into(),
        region: label(r.region_id.map(|id| id.to_string())).into(),
        status: label(r.status.map(|s| s.to_ascii_uppercase())).into(),
        created_at: label(r.created_at).into(),
        id: label(Some(r.id)).into(),
        ip: label(ip).into(),
        tags: r
            .tags
            .into_iter()
            .flatten()
            .filter_map(|(key, value)| {
                let clean =
                    |text: &str| text.chars().filter(|c| !c.is_control()).collect::<String>();
                let key = clean(&key);
                (!key.trim().is_empty()).then(|| (key, clean(&value)))
            })
            .collect(),
    }
}

fn clean_name(value: Option<&String>) -> Option<String> {
    let name = label(value.cloned());
    (name != "—").then_some(name)
}

fn label(value: Option<String>) -> String {
    let text: String = value
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    if text.trim().is_empty() {
        "—".into()
    } else {
        text
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    pub(crate) fn mock(
        routes: Vec<(&'static str, u16, &'static str)>,
    ) -> (String, thread::JoinHandle<()>) {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", socket.local_addr().unwrap());
        let task = thread::spawn(move || {
            for (path, status, body) in routes {
                let (mut conn, _) = socket.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(&mut conn);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    request.push_str(&line);
                }
                assert!(
                    request.starts_with(&format!("GET {path} HTTP/1.1\r\n")),
                    "{request}"
                );
                assert!(request
                    .to_ascii_lowercase()
                    .contains("authorization: apikey synthetic-test-key\r\n"));
                write!(conn, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (url, task)
    }

    #[test]
    fn log_time_includes_seconds_in_utc() {
        assert_eq!(
            utc_time(UNIX_EPOCH + Duration::from_secs(86_400 + 3 * 3600 + 4 * 60 + 5)),
            "03:04:05"
        );
    }

    #[test]
    fn http_log_keeps_actual_prefixed_path_status_and_id_without_body_or_key() {
        let (url, task) = mock(vec![(
            "/cloud/v1/projects?limit=100&offset=0",
            404,
            r#"{"request_id":"test-404","detail":"private-response-content"}"#,
        )]);
        let client = Api::new_inner(&format!("{url}/cloud"), "synthetic-test-key", true).unwrap();
        assert_eq!(client.origin(), url);
        assert_eq!(
            client.clone().projects().err().unwrap(),
            "HTTP 404 · request_id test-404"
        );
        let logs = client.request_logs();
        assert_eq!(logs.len(), 1);
        let entry = &logs[0];
        assert_eq!(entry.outcome, "HTTP 404");
        assert_eq!(entry.status, Some(404));
        assert_eq!(entry.uri, "cloud/v1/projects?limit=100&offset=0");
        assert_eq!(entry.request_id.as_deref(), Some("test-404"));
        let rendered = format!("{entry:?}");
        assert!(
            !rendered.contains("synthetic-test-key")
                && !rendered.contains("private-response-content")
        );
        task.join().unwrap();
    }

    #[test]
    fn a_non_200_response_marks_only_its_own_batch() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects?limit=100&offset=0",
                201,
                r#"{"results":[]}"#,
            ),
            (
                "/cloud/v1/projects?limit=100&offset=0",
                200,
                r#"{"results":[]}"#,
            ),
        ]);
        let mut client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let stale_worker = client.clone();
        client.begin_batch();
        assert!(stale_worker.projects().is_ok());
        assert!(stale_worker.has_unexpected_status());
        assert!(!client.has_unexpected_status());
        assert!(client.projects().is_ok());
        assert!(!client.has_unexpected_status());
        task.join().unwrap();
    }

    #[test]
    fn auto_inventory_fetches_one_page_and_respects_total_count() {
        let (url, server) = mock(vec![
            (
                "/cloud/v1/projects/7/instances?limit=100&offset=0",
                200,
                r#"{"count":2,"results":[{"id":"vm-1"}]}"#,
            ),
            (
                "/cloud/v1/projects/7/instances?limit=100&offset=1",
                200,
                r#"{"count":2,"results":[{"id":"vm-2"}]}"#,
            ),
        ]);
        let api = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let first = api.inventory_page(7, Kind::Vm, 0).unwrap();
        assert!(!first.complete);
        assert_eq!(first.rows[0].id, "vm-1");
        assert_eq!(api.request_logs().len(), 1);
        let second = api.inventory_page(7, Kind::Vm, 1).unwrap();
        assert!(second.complete);
        assert_eq!(second.rows[0].id, "vm-2");
        server.join().unwrap();
    }

    #[test]
    fn region_list_uses_keystone_name_not_display_name() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/regions?limit=100&offset=0",
                200,
                r#"{"results":[{"id":12,"name":"Display","keystone_name":"ED-9"}]}"#,
            ),
            (
                "/cloud/v1/regions?limit=100&offset=1",
                200,
                r#"{"results":[]}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        assert_eq!(
            client.region_names().unwrap().get(&12).map(String::as_str),
            Some("ED-9")
        );
        task.join().unwrap();
    }

    #[test]
    fn project_list_follows_offsets_and_uses_only_get() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects?limit=100&offset=0",
                200,
                r#"{"count":2,"results":[{"id":7,"name":"QA","client_id":123}]}"#,
            ),
            (
                "/cloud/v1/projects?limit=100&offset=1",
                200,
                r#"{"count":2,"results":[{"id":8,"name":"Lab"}]}"#,
            ),
            (
                "/cloud/v1/projects?limit=100&offset=2",
                200,
                r#"{"count":2,"results":[]}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let items = client.projects().unwrap();
        assert_eq!(items.iter().map(|p| p.id).collect::<Vec<_>>(), [7, 8]);
        assert_eq!(items[0].client_id, Some(123));
        assert_eq!(items[1].client_id, None);
        task.join().unwrap();
    }

    #[test]
    fn inventory_tags_come_from_both_existing_list_routes() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects/7/instances?limit=100&offset=0",
                200,
                r#"{"results":[{"id":"vm","tags":{"suite":"terraform","env":"test","empty":""},"system_tags":{"hidden":"value"}},{"id":"none","tags":null},{"id":"missing"}]}"#,
            ),
            (
                "/cloud/v1/projects/7/instances?limit=100&offset=3",
                200,
                r#"{"results":[]}"#,
            ),
            (
                "/cloud/v1/projects/7/baremetal/servers?limit=100&offset=0",
                200,
                r#"{"results":[{"id":"bm","tags":{"owner":"q\u001ba"}},{"id":"empty","tags":{}}]}"#,
            ),
            (
                "/cloud/v1/projects/7/baremetal/servers?limit=100&offset=2",
                200,
                r#"{"results":[]}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let vm = client.resources(7, Kind::Vm).unwrap();
        assert_eq!(
            vm[0].tags,
            [
                ("empty".into(), "".into()),
                ("env".into(), "test".into()),
                ("suite".into(), "terraform".into())
            ]
        );
        assert!(vm[1].tags.is_empty());
        assert!(vm[2].tags.is_empty());
        let bm = client.resources(7, Kind::BareMetal).unwrap();
        assert_eq!(bm[0].tags, [("owner".into(), "qa".into())]);
        assert!(bm[1].tags.is_empty());
        task.join().unwrap();
    }

    #[test]
    fn loads_instances_and_bare_metal_on_documented_global_paths() {
        let (url, task) = mock(vec![
            (
                "/proxy/cloud/v1/projects/7/instances?limit=100&offset=0",
                200,
                r#"{"count":1,"results":[{"id":"vm-1","name":"VM","status":"active","region_id":12,"created_at":"2023-11-07T05:31:56Z","interfaces":[{"ip_assignments":[{"ip_address":"192.0.2.8"}]}]}]}"#,
            ),
            (
                "/proxy/cloud/v1/projects/7/instances?limit=100&offset=1",
                200,
                r#"{"results":[]}"#,
            ),
            (
                "/proxy/cloud/v1/projects/7/baremetal/servers?limit=100&offset=0",
                403,
                r#"{"detail":"sensitive body","request_id":"req-403"}"#,
            ),
        ]);
        let client =
            Api::new_inner(&format!("{url}/proxy/cloud/"), "synthetic-test-key", true).unwrap();
        let vm = client.resources(7, Kind::Vm).unwrap();
        assert_eq!(
            (
                vm[0].region.as_ref(),
                vm[0].status.as_ref(),
                vm[0].ip.as_ref()
            ),
            ("12", "ACTIVE", "192.0.2.8")
        );
        assert_eq!(vm[0].created_at, "2023-11-07T05:31:56Z");
        let message = client.resources(7, Kind::BareMetal).err().unwrap();
        assert!(
            message.contains("403")
                && message.contains("req-403")
                && !message.contains("sensitive")
        );
        task.join().unwrap();
    }

    #[test]
    fn single_resource_get_retains_only_supported_detail_fields() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects/7/instances/vm-1",
                200,
                r#"{"id":"vm-1","name":"VM","flavor_name":"g3","data_volume_ids":["volume-1"],"user_data":"private","interfaces":[{"ip_assignments":[{"ip_address":"192.0.2.8","floating_ip":{"ip_address":"203.0.113.9"}}]}]}"#,
            ),
            (
                "/cloud/v1/projects/7/baremetal/servers/bm-1",
                200,
                r#"{"id":"bm-1","flavor_name":"bm3","image_id":"test-image","status":"active"}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let vm = client
            .resource_details(&DetailKey {
                project_id: 7,
                kind: Kind::Vm,
                id: "vm-1".into(),
            })
            .unwrap();
        assert_eq!(vm.flavor, "g3");
        assert_eq!(vm.volumes.len(), 1);
        assert_eq!(vm.volumes[0].id, "volume-1");
        assert_eq!(vm.volumes[0].size_gib, None);
        assert!(vm.networks[0].network.is_none());
        assert_eq!(vm.networks[0].ips, ["192.0.2.8"]);
        assert_eq!(vm.networks[0].floating_ips, ["203.0.113.9"]);
        let bm = client
            .resource_details(&DetailKey {
                project_id: 7,
                kind: Kind::BareMetal,
                id: "bm-1".into(),
            })
            .unwrap();
        assert_eq!(bm.flavor, "bm3");
        assert_eq!(bm.image_id, "test-image");
        assert_eq!(bm.status, "ACTIVE");
        assert!(client
            .request_logs()
            .iter()
            .all(|log| !log.uri.contains('?')));
        task.join().unwrap();
    }

    #[test]
    fn vm_detail_batch_reads_attached_volumes_then_resolves_missing_image_name() {
        let (url, task) = mock(vec![
            (
                "/proxy/cloud/v1/projects/7/instances/vm-1",
                200,
                r#"{"id":"vm-1","region_id":12,"boot_volume_id":"boot-1","data_volume_ids":["data-1","boot-1","data-1"]}"#,
            ),
            (
                "/proxy/cloud/v1/volumes/7/12?instance_id=vm-1&limit=1000&offset=0",
                200,
                r#"{"results":[{"id":"unrelated","size":4},{"id":"data-1","size":100,"volume_type":"standard","bootable":true,"volume_image_metadata":{"image_id":"wrong-image","image_name":"Wrong"}},{"id":"boot-1","size":25,"volume_type":"ssd_hiiops","volume_image_metadata":{"image_id":"image-1"}}]}"#,
            ),
            (
                "/proxy/cloud/v1/images/7/12/image-1",
                200,
                r#"{"id":"image-1","name":"Ubuntu 24.04"}"#,
            ),
        ]);
        let client =
            Api::new_inner(&format!("{url}/proxy/cloud"), "synthetic-test-key", true).unwrap();
        let vm = client
            .resource_details(&DetailKey {
                project_id: 7,
                kind: Kind::Vm,
                id: "vm-1".into(),
            })
            .unwrap();
        assert_eq!(vm.image_id, "image-1");
        assert_eq!(vm.image_name, "Ubuntu 24.04");
        assert_eq!(vm.volumes.len(), 2);
        assert_eq!(
            (
                &*vm.volumes[0].id,
                vm.volumes[0].boot,
                vm.volumes[0].size_gib,
                &*vm.volumes[0].volume_type
            ),
            ("boot-1", true, Some(25), "ssd_hiiops")
        );
        assert_eq!(
            (
                &*vm.volumes[1].id,
                vm.volumes[1].boot,
                vm.volumes[1].size_gib,
                &*vm.volumes[1].volume_type
            ),
            ("data-1", false, Some(100), "standard")
        );
        assert_eq!(client.request_logs().len(), 3);
        task.join().unwrap();
    }

    #[test]
    fn missing_volume_metadata_keeps_boot_and_data_ids_and_explicit_image() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects/7/instances/vm-1",
                200,
                r#"{"id":"vm-1","region_id":12,"boot_volume_id":"boot-1","data_volume_ids":["data-1"],"image_id":"image-1","image_name":"Ubuntu"}"#,
            ),
            (
                "/cloud/v1/volumes/7/12?instance_id=vm-1&limit=1000&offset=0",
                403,
                r#"{"request_id":"test-v403"}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let vm = client
            .resource_details(&DetailKey {
                project_id: 7,
                kind: Kind::Vm,
                id: "vm-1".into(),
            })
            .unwrap();
        assert_eq!(
            vm.volumes
                .iter()
                .map(|v| (v.id.as_str(), v.boot, v.size_gib))
                .collect::<Vec<_>>(),
            [("boot-1", true, None), ("data-1", false, None)]
        );
        assert_eq!(
            (vm.image_id.as_str(), vm.image_name.as_str()),
            ("image-1", "Ubuntu")
        );
        assert!(vm.metadata_error.as_deref().unwrap().contains("test-v403"));
        assert_eq!(client.request_logs().len(), 2);
        task.join().unwrap();
    }

    #[test]
    fn detail_batch_groups_ips_and_subnet_ids_by_network_without_subnet_requests() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects/7/baremetal/servers/bm-1",
                200,
                r#"{
              "id":"bm-1","region_id":12,"interfaces":[
                {"network_id":"net-1","ip_assignments":[{"ip_address":"192.0.2.4","subnet_id":"subnet-1","floating_ip":{"ip_address":"203.0.113.9"}}]},
                {"network_id":"net-1","ip_assignments":[
                  {"ip_address":"192.0.2.5","subnet_id":"subnet-1"},
                  {"ip_address":"192.0.2.6","subnet_id":"subnet-2"}]},
                {"network_id":"net-2","ip_assignments":[{"ip_address":"198.51.100.1","subnet_id":"subnet-3","subnet_name":"Not shown"}]}
              ]
            }"#,
            ),
            (
                "/cloud/v1/networks/7/12/net-1",
                200,
                r#"{"id":"net-1","name":"QA private"}"#,
            ),
            (
                "/cloud/v1/networks/7/12/net-2",
                404,
                r#"{"request_id":"test-n404"}"#,
            ),
        ]);
        let client = Api::new_inner(&url, "synthetic-test-key", true).unwrap();
        let result = client
            .resource_details(&DetailKey {
                project_id: 7,
                kind: Kind::BareMetal,
                id: "bm-1".into(),
            })
            .unwrap();
        assert_eq!(
            result.networks[0].ips,
            ["192.0.2.4", "192.0.2.5", "192.0.2.6"]
        );
        assert_eq!(result.networks[0].floating_ips, ["203.0.113.9"]);
        assert_eq!(result.networks[1].ips, ["198.51.100.1"]);
        assert!(result.networks[1].floating_ips.is_empty());
        assert_eq!(result.networks.len(), 2);
        let net = result.networks[0].network.as_ref().unwrap();
        assert_eq!(
            (net.id.as_str(), net.name.as_deref()),
            ("net-1", Some("QA private"))
        );
        assert_eq!(result.networks[0].subnet_ids, ["subnet-1", "subnet-2"]);
        assert_eq!(result.networks[1].subnet_ids, ["subnet-3"]);
        assert_eq!(result.networks[1].network.as_ref().unwrap().id, "net-2");
        assert!(result.networks[1].network.as_ref().unwrap().name.is_none());
        assert!(result
            .metadata_error
            .as_deref()
            .unwrap()
            .contains("test-n404"));
        assert_eq!(client.request_logs().len(), 3);
        task.join().unwrap();
    }

    #[test]
    fn plaintext_and_urls_with_credentials_are_rejected() {
        assert!(Api::new("http://127.0.0.1", "synthetic-test-key").is_err());
        assert!(Api::new("https://user@example.org", "synthetic-test-key").is_err());
        assert!(Api::new("https://example.org", "bad\nkey").is_err());
    }
}
