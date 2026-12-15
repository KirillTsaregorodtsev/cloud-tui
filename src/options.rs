use serde::Deserialize;
use std::{path::Path, time::Duration};

pub const DEFAULT_POLL_INTERVAL_SECS: u64 = 5;

pub const HELP: &str = r#"cloud-tui [--demo | --live [--base-url HTTPS_URL] [--config PATH] [--api-key KEY]]
Without --live, runs offline demo. In live mode:
  URL: --base-url > GCLOUD_API_URL > config base_url (required)
  key: --api-key > GCLOUD_API_KEY > config api_key
  Config poll_interval_secs: 5 by default, 0 to disable automatic polling.
  Config is a private JSON file. Prefer GCLOUD_API_KEY to passing a key as an argument."#;

pub enum Launch {
    Help,
    Demo,
    Live {
        base: String,
        key: String,
        poll_interval: Option<Duration>,
    },
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    base_url: Option<String>,
    api_key: Option<String>,
    poll_interval_secs: Option<u64>,
}

pub fn parse(
    args: impl IntoIterator<Item = String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Launch, String> {
    let mut args = args.into_iter();
    let (mut demo, mut live, mut base, mut key, mut config) = (false, false, None, None, None);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Ok(Launch::Help),
            "--demo" => demo = true,
            "--live" => live = true,
            "--base-url" | "--api-key" | "--config" => {
                let val = args
                    .next()
                    .filter(|s| !s.starts_with("--") && !s.trim().is_empty())
                    .ok_or_else(|| format!("{arg} requires a value"))?;
                match arg.as_str() {
                    "--base-url" => base = Some(val),
                    "--api-key" => key = Some(val),
                    _ => config = Some(val),
                }
            }
            _ => return Err("Unrecognized argument; see --help".into()),
        }
    }
    if live && demo {
        return Err("Choose either --live or --demo".into());
    }
    if !live {
        if base.is_some() || key.is_some() || config.is_some() {
            return Err("API options require --live".into());
        }
        return Ok(Launch::Demo);
    }
    let file = config
        .map(|path| read_config(Path::new(&path)))
        .transpose()?
        .unwrap_or_default();
    let base = base
        .or_else(|| env("GCLOUD_API_URL").filter(|s| !s.trim().is_empty()))
        .or(file.base_url)
        .ok_or("Set the HTTPS API URL with --base-url, GCLOUD_API_URL, or base_url in --config")?;
    let key = key
        .or_else(|| env("GCLOUD_API_KEY").filter(|s| !s.trim().is_empty()))
        .or(file.api_key)
        .ok_or("Set GCLOUD_API_KEY, --api-key or api_key in --config")?;
    let secs = file
        .poll_interval_secs
        .unwrap_or(DEFAULT_POLL_INTERVAL_SECS);
    Ok(Launch::Live {
        base,
        key,
        poll_interval: (secs != 0).then(|| Duration::from_secs(secs)),
    })
}

fn read_config(path: &Path) -> Result<Config, String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|_| "Could not open config file".to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = file
            .metadata()
            .map_err(|_| "Could not inspect config file".to_string())?;
        if !meta.is_file() || meta.permissions().mode() & 0o077 != 0 {
            return Err("Config must be a regular file private to you (chmod 600)".into());
        }
    }
    let mut bytes = vec![];
    file.by_ref()
        .take(65537)
        .read_to_end(&mut bytes)
        .map_err(|_| "Could not read config file".to_string())?;
    if bytes.len() > 65536 {
        return Err("Config file is too large".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| {
        "Invalid JSON config; supported fields: base_url, api_key, poll_interval_secs".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read(args: &[&str]) -> Result<Launch, String> {
        parse(args.iter().map(|s| (*s).into()), |key| match key {
            "GCLOUD_API_KEY" => Some("dummy-env-key".into()),
            "GCLOUD_API_URL" => Some("https://example.com".into()),
            _ => None,
        })
    }
    #[test]
    fn demo_is_offline_even_with_env() {
        assert!(matches!(read(&[]).unwrap(), Launch::Demo));
    }
    #[test]
    fn explicit_flags_override_env() {
        let Launch::Live {
            base,
            key,
            poll_interval,
        } = read(&[
            "--live",
            "--base-url",
            "https://example.org",
            "--api-key",
            "dummy-cli-key",
        ])
        .unwrap()
        else {
            panic!()
        };
        assert_eq!(base, "https://example.org");
        assert_eq!(key, "dummy-cli-key");
        assert_eq!(poll_interval, Some(Duration::from_secs(5)));
    }
    #[test]
    fn help_describes_the_poll_interval_setting() {
        assert!(HELP.contains("poll_interval_secs"));
    }

    #[test]
    fn errors_do_not_echo_unknown_argument_values() {
        let err = read(&["--mystery=dummy-sensitive"]).err().unwrap();
        assert!(!err.contains("dummy-sensitive"));
    }
    #[cfg(unix)]
    #[test]
    fn private_config_is_used_only_below_env_and_flags() {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let path =
            std::env::temp_dir().join(format!("cloud-tui-config-test-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        file.write_all(br#"{"base_url":"https://example.org","api_key":"synthetic-file-key","poll_interval_secs":12}"#)
            .unwrap();
        drop(file);
        let args = || {
            vec![
                "--live".into(),
                "--config".into(),
                path.to_str().unwrap().into(),
            ]
        };
        let Launch::Live {
            base,
            key,
            poll_interval,
        } = parse(args(), |_| None).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (base.as_str(), key.as_str()),
            ("https://example.org", "synthetic-file-key")
        );
        let Launch::Live { key, .. } = parse(args(), |k| {
            (k == "GCLOUD_API_KEY").then(|| "synthetic-env-key".into())
        })
        .unwrap() else {
            panic!()
        };
        assert_eq!(key, "synthetic-env-key");
        assert_eq!(poll_interval, Some(Duration::from_secs(12)));
        std::fs::write(&path, br#"{"base_url":"https://example.org","api_key":"synthetic-file-key","poll_interval_secs":0}"#).unwrap();
        assert!(matches!(
            parse(args(), |_| None).unwrap(),
            Launch::Live {
                poll_interval: None,
                ..
            }
        ));
        std::fs::write(&path, br#"{"base_url":"https://example.org","api_key":"synthetic-file-key","poll_interval_secs":-1}"#).unwrap();
        assert!(parse(args(), |_| None).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(parse(args(), |_| None).is_err());
        std::fs::remove_file(path).unwrap();
    }
}
