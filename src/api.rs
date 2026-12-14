use crate::app::{Kind, Project, Resource};
use reqwest::{
    blocking::Client,
    header::{HeaderValue, AUTHORIZATION},
    redirect::Policy,
    Url,
};
use serde::{de::DeserializeOwned, Deserialize};
use std::{
    collections::{HashSet, VecDeque},
    io::Read,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const PAGE_SIZE: usize = 100;
const MAX_BODY: u64 = 8 * 1024 * 1024;
const MAX_LOGS: usize = 10;

#[derive(Clone)]
pub struct Api {
    base: Url,
    key: HeaderValue,
    client: Client,
    logs: Arc<Mutex<VecDeque<String>>>,
}

#[derive(Deserialize)]
struct Page<T> {
    results: Vec<T>,
}

#[derive(Deserialize)]
struct ProjectRow {
    id: u64,
    name: String,
}

#[derive(Deserialize)]
struct ResourceRow {
    id: String,
    name: Option<String>,
    region_id: Option<u64>,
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
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| "Could not initialize HTTPS client".to_string())?;
        Ok(Self {
            base,
            key,
            client,
            logs: Arc::default(),
        })
    }

    pub fn request_logs(&self) -> Vec<String> {
        self.logs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn log_request(&self, result: &str, target: &str, elapsed: Duration) {
        let mut logs = self.logs.lock().unwrap_or_else(|e| e.into_inner());
        if logs.len() == MAX_LOGS {
            logs.pop_front();
        }
        logs.push_back(format!(
            "GET {result} · {} ms · {target}",
            elapsed.as_millis()
        ));
    }

    pub fn projects(&self) -> Result<Vec<Project>, String> {
        Ok(self
            .list("v1/projects", |p: &ProjectRow| p.id)?
            .into_iter()
            .map(|p| Project {
                id: p.id,
                name: label(Some(p.name)),
            })
            .collect())
    }

    pub fn resources(&self, project_id: u64, kind: Kind) -> Result<Vec<Resource>, String> {
        let suffix = match kind {
            Kind::Vm => "instances",
            Kind::BareMetal => "baremetal/servers",
        };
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
                    id: label(Some(r.id)).into(),
                    ip: label(ip).into(),
                }
            })
            .collect())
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
            // Only the path and our own numeric paging parameters are shown.
            let secret = self
                .key
                .to_str()
                .unwrap_or_default()
                .trim_start_matches("APIKey ");
            let target = format!("{}?limit={PAGE_SIZE}&offset={offset}", url.path())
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
                    self.log_request(error, &target, started.elapsed());
                    error.to_string()
                })?;
            let status = response.status();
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
            let outcome = match id {
                Some(id) => format!("HTTP {} · request_id {id}", status.as_u16()),
                None => format!("HTTP {}", status.as_u16()),
            };
            self.log_request(&outcome, &target, started.elapsed());
            read.map_err(|_| "Could not read API response".to_string())?;
            if !status.is_success() {
                return Err(outcome);
            }
            if bytes.len() as u64 > MAX_BODY {
                return Err("API response exceeds 8 MiB".into());
            }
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
    fn http_log_keeps_actual_prefixed_path_status_and_id_without_body_or_key() {
        let (url, task) = mock(vec![(
            "/cloud/v1/projects?limit=100&offset=0",
            404,
            r#"{"request_id":"test-404","detail":"private-response-content"}"#,
        )]);
        let client = Api::new_inner(&format!("{url}/cloud"), "synthetic-test-key", true).unwrap();
        assert_eq!(
            client.clone().projects().err().unwrap(),
            "HTTP 404 · request_id test-404"
        );
        let logs = client.request_logs();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].contains("GET HTTP 404 · request_id test-404"));
        assert!(logs[0].contains("/cloud/v1/projects?limit=100&offset=0"));
        assert!(
            !logs[0].contains("synthetic-test-key")
                && !logs[0].contains("private-response-content")
        );
        task.join().unwrap();
    }

    #[test]
    fn project_list_follows_offsets_and_uses_only_get() {
        let (url, task) = mock(vec![
            (
                "/cloud/v1/projects?limit=100&offset=0",
                200,
                r#"{"count":2,"results":[{"id":7,"name":"QA"}]}"#,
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
        task.join().unwrap();
    }

    #[test]
    fn loads_instances_and_bare_metal_on_documented_global_paths() {
        let (url, task) = mock(vec![
            (
                "/proxy/cloud/v1/projects/7/instances?limit=100&offset=0",
                200,
                r#"{"count":1,"results":[{"id":"vm-1","name":"VM","status":"active","region_id":12,"interfaces":[{"ip_assignments":[{"ip_address":"192.0.2.8"}]}]}]}"#,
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
        let message = client.resources(7, Kind::BareMetal).err().unwrap();
        assert!(
            message.contains("403")
                && message.contains("req-403")
                && !message.contains("sensitive")
        );
        task.join().unwrap();
    }

    #[test]
    fn plaintext_and_urls_with_credentials_are_rejected() {
        assert!(Api::new("http://127.0.0.1", "synthetic-test-key").is_err());
        assert!(Api::new("https://user@example.org", "synthetic-test-key").is_err());
        assert!(Api::new("https://example.org", "bad\nkey").is_err());
    }
}
