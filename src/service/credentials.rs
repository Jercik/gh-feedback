use std::env;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use url::Url;

use super::Service;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Credentials {
    service_url: String,
    capability_token: String,
}

fn config_directory() -> Result<PathBuf> {
    #[cfg(not(target_os = "macos"))]
    if let Some(dir) = env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home =
        env::home_dir().context("Cannot locate the home directory for review credentials")?;
    Ok(home.join(if cfg!(target_os = "macos") {
        "Library/Preferences"
    } else {
        ".config"
    }))
}

fn credential_path(config: &Path, host: &str, slug: &str) -> Result<PathBuf> {
    ensure!(
        host.split('.').all(|part| !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')),
        "Invalid Forgejo host for a review credential path: {host}"
    );
    let component = |s: &str| {
        !matches!(s, "" | "." | "..")
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
    };
    let (owner, repo) = slug
        .split_once('/')
        .filter(|(owner, repo)| component(owner) && component(repo))
        .ok_or_else(|| anyhow!("Invalid repository slug for a review credential path: {slug}"))?;
    Ok(config
        .join("j4k-review/repos")
        .join(host)
        .join(owner)
        .join(format!("{repo}.json")))
}

fn service_origin(input: &str) -> Result<String> {
    let url = Url::parse(input).map_err(|_| anyhow!("Review service URL is not a valid URL"))?;
    ensure!(
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none_or(str::is_empty)
            && url.fragment().is_none_or(str::is_empty),
        "Review service URL must be a credential-free https origin"
    );
    Ok(url.origin().ascii_serialization())
}

impl Service {
    pub(super) fn connect(host: &str, slug: &str) -> Result<Self> {
        let credentials = match (
            env::var_os("REVIEW_SERVICE_URL"),
            env::var_os("REVIEW_CAPABILITY_TOKEN"),
        ) {
            (Some(url), Some(token)) => Credentials {
                service_url: url
                    .into_string()
                    .map_err(|_| anyhow!("Review service URL is not a valid URL"))?,
                capability_token: token
                    .into_string()
                    .map_err(|_| anyhow!("Invalid review capability token"))?,
            },
            (None, None) => Credentials::read(&config_directory()?, host, slug)?,
            _ => bail!("REVIEW_SERVICE_URL and REVIEW_CAPABILITY_TOKEN must be provided together"),
        };
        Ok(Self::new(
            host,
            slug,
            service_origin(&credentials.service_url)?,
            credentials.capability_token,
        ))
    }
}

impl Credentials {
    fn read(config: &Path, host: &str, slug: &str) -> Result<Self> {
        let file = credential_path(config, host, slug)?;
        let name = file.display();
        let metadata = fs::symlink_metadata(&file).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                anyhow!("No review service credential for {slug} on {host}: expected {name}, or set REVIEW_SERVICE_URL and REVIEW_CAPABILITY_TOKEN")
            } else {
                anyhow!("Cannot access review credential {name}: {err}")
            }
        })?;
        ensure!(
            metadata.is_file(),
            "Review credential {name} must be a regular file"
        );
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "Review credential {name} is accessible to others; run: chmod 600 {name}"
        );
        let bytes =
            fs::read(&file).with_context(|| format!("Cannot read review credential {name}"))?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow!(
            "Review credential {name} is not valid: expected JSON {{\"serviceUrl\": \"...\", \"capabilityToken\": \"...\"}}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn uses_repo_scoped_files_without_path_traversal() {
        let config = Path::new("/cfg");
        assert_eq!(
            credential_path(config, "code.j4k.dev", "owner/repo").unwrap(),
            Path::new("/cfg/j4k-review/repos/code.j4k.dev/owner/repo.json")
        );
        assert!(credential_path(config, "Code.j4k.dev", "o/r").is_err());
        assert!(credential_path(config, "a..b", "o/r").is_err());
        assert!(credential_path(config, "a/b", "o/r").is_err());
        assert!(credential_path(config, "a", "../r").is_err());
        assert!(credential_path(config, "a", "o/..").is_err());
        assert!(credential_path(config, "a", "a/b/c").is_err());
    }

    #[test]
    fn accepts_https_origins_only() {
        assert_eq!(
            service_origin("https://REVIEW.example.test:443/").unwrap(),
            "https://review.example.test"
        );
        assert!(service_origin("http://review.example.test").is_err());
        assert!(service_origin("https://user:pw@review.example.test").is_err());
        assert!(service_origin("https://review.example.test/v1").is_err());
        assert!(service_origin("https://review.example.test/?a=1").is_err());
        assert!(service_origin("https://review.example.test/#x").is_err());
    }

    #[test]
    fn refuses_links_and_other_access_and_does_not_quote_broken_credentials() -> Result<()> {
        let config = tempfile::tempdir()?;
        let file = config
            .path()
            .join("j4k-review/repos/forge.test/org/tool.json");
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(
            &file,
            r#"{"serviceUrl":"https://review.example.test","capabilityToken":"fixture"}"#,
        )?;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        let read = |slug| Credentials::read(config.path(), "forge.test", slug);
        assert_eq!(read("org/tool")?.capability_token, "fixture");
        symlink(&file, file.with_file_name("link.json"))?;
        assert!(
            read("org/link")
                .err()
                .unwrap()
                .to_string()
                .contains("must be a regular file")
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640))?;
        assert!(
            read("org/tool")
                .err()
                .unwrap()
                .to_string()
                .contains("chmod 600")
        );
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        fs::write(
            &file,
            r#"{"serviceUrl":"https://review.example.test","capabilityToken": SECRET"#,
        )?;
        let error = read("org/tool").err().unwrap().to_string();
        assert!(error.ends_with(
            r#"is not valid: expected JSON {"serviceUrl": "...", "capabilityToken": "..."}"#
        ));
        assert!(!error.contains("SECRET"));
        Ok(())
    }
}
