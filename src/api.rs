use crate::app::{DetailKey, Kind, Project, Resource, ResourceDetails};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION},
    redirect::Policy,
    Url,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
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
}

#[derive(Deserialize)]
struct Interface {
    ip_assignments: Option<Vec<InterfaceIp>>,
}
#[derive(Deserialize)]
struct InterfaceIp {
    ip_address: String,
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
    boot_volume_id: Option<String>,
    data_volume_ids: Option<Vec<String>>,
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

    fn new_inner(base: &str, key: &str, allow_loopback: bool) -> Result<Self, String> {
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
            .map(|r| {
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
                }
            })
            .collect())
    }

    pub fn resource_details(&self, key: &DetailKey) -> Result<ResourceDetails, String> {
        if key.id.is_empty()
            || key.id.len() > 128
            || !key
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("Invalid resource ID".into());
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
        let row: DetailsRow = serde_json::from_slice(&self.get_bytes(url, true)?)
            .map_err(|_| "Unexpected resource details response".to_string())?;
        if row.resource.id != key.id {
            return Err("API returned details for a different resource".into());
        }
        let mut ips = Vec::new();
        let mut public_ips = Vec::new();
        let interfaces = row.resource.interfaces.unwrap_or_default();
        let ports = interfaces.len();
        for assignment in interfaces
            .into_iter()
            .flat_map(|i| i.ip_assignments.into_iter().flatten())
        {
            if let Ok(ip) = assignment.ip_address.parse::<std::net::IpAddr>() {
                if ips.len() < 12 && !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            if let Some(ip) = assignment
                .floating_ip
                .and_then(|x| x.ip_address.parse::<std::net::IpAddr>().ok())
            {
                if public_ips.len() < 12 && !public_ips.contains(&ip) {
                    public_ips.push(ip);
                }
            }
        }
        Ok(ResourceDetails {
            name: label(row.resource.name),
            status: label(row.resource.status.map(|s| s.to_ascii_uppercase())),
            region_id: row.resource.region_id,
            flavor: label(row.flavor_name),
            created_at: label(row.resource.created_at),
            updated_at: label(row.updated_at),
            image_id: label(row.image_id),
            boot_volume_id: label(row.boot_volume_id),
            data_volumes: row.data_volume_ids.map_or(0, |v| v.len()),
            ports,
            ips: ips.into_iter().map(|v| v.to_string()).collect(),
            public_ips: public_ips.into_iter().map(|v| v.to_string()).collect(),
        })
    }

    fn get_bytes(&self, url: Url, require_ok: bool) -> Result<Vec<u8>, String> {
        // Log from the cloud path onward, plus only our own paging query.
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
        let response = self
            .client
            .get(url)
            .header(AUTHORIZATION, self.key.clone())
            .header("Accept", "application/json")
            .send()
            .map_err(|e| {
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
        read.map_err(|_| "Could not read API response".to_string())?;
        if !status.is_success() || (require_ok && status != reqwest::StatusCode::OK) {
            return Err(outcome);
        }
        if bytes.len() as u64 > MAX_BODY {
            return Err("API response exceeds 8 MiB".into());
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
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    fn mock(routes: Vec<(&'static str, u16, &'static str)>) -> (String, thread::JoinHandle<()>) {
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
        assert_eq!(vm.data_volumes, 1);
        assert_eq!(vm.ips, ["192.0.2.8"]);
        assert_eq!(vm.public_ips, ["203.0.113.9"]);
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
    fn plaintext_and_urls_with_credentials_are_rejected() {
        assert!(Api::new("http://127.0.0.1", "synthetic-test-key").is_err());
        assert!(Api::new("https://user@example.org", "synthetic-test-key").is_err());
        assert!(Api::new("https://example.org", "bad\nkey").is_err());
    }
}
