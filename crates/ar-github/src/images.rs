//! Fetching the images other people attach on GitHub
//! ([`ar_tasks::hosted::images`]). The token goes to `github.com` with the first request only:
//! GitHub answers with a signed address elsewhere, which gets no credentials.

use std::path::PathBuf;
use std::time::Duration;

use ar_data::sync::Connector as _;
use ar_http::Http;
use ar_tasks::Host;
use ar_tasks::hosted::images::{ImageFetcher, MAX_BYTES, Missed};

use crate::{GithubConnector, Sources};

const HOST: &str = "github.com";

/// The connector `github-images`, keeping them in `dir`.
pub fn images(sources: Sources, http: Http, dir: PathBuf) -> ImageFetcher {
    // Its own, for the token and what's known of it.
    let github = std::sync::Arc::new(std::sync::Mutex::new(GithubConnector::new(sources)));
    let status = github.clone();
    ImageFetcher::new(
        Host::Github,
        "github-images",
        dir,
        move || status.lock().unwrap_or_else(std::sync::PoisonError::into_inner).status(),
        move |url, stop| {
            let token = github.lock().unwrap_or_else(std::sync::PoisonError::into_inner).token();
            let Some((token, _)) = token else { return Err(Missed::Later(Duration::from_mins(1))) };
            download(&http, &token, url, stop)
        },
    )
}

fn download(http: &Http, token: &str, url: &str, stop: &dyn Fn() -> bool) -> Result<Vec<u8>, Missed> {
    if !ar_http::is_at(url, HOST) {
        return Err(Missed::Failed("Not an address of GitHub's".into()));
    }
    let (response, bytes) = http.download(url, &format!("Bearer {token}"), MAX_BYTES, stop).map_err(|error| {
        match error {
            ar_http::Error::Offline(_) => Missed::Offline,
            // What curl says may hold the signed address.
            ar_http::Error::Failed(_) => Missed::Failed("Could not be downloaded".into()),
        }
    })?;
    match response.status {
        200..300 => Ok(bytes),
        429 => Err(Missed::Later(Duration::from_secs(response.retry_after.unwrap_or(60)))),
        status => Err(Missed::Failed(format!("HTTP {status}"))),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// A `curl` that logs each request and redirects the first.
    fn fake(dir: &std::path::Path) -> Http {
        let program = dir.join("curl");
        let log = dir.join("log");
        std::fs::write(
            &program,
            format!(
                "#!/bin/sh\ninput=$(cat)\nprintf '%s\\n--\\n' \"$input\" >> '{log}'\ncase \"$input\" in *'url = \"https://github.com/'*) printf '\\nheaders:{{\"location\":[\"https://objects.test/a?sig=1\"]}}\\n302';; *) printf 'bytes\\n200';; esac\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        Http::with_curl(program)
    }

    #[test]
    fn the_token_goes_to_github_and_not_past_its_redirect() {
        let dir = tempfile::tempdir().unwrap();
        let http = fake(dir.path());
        let got = download(&http, "ghp_x", "https://github.com/user-attachments/assets/1", &|| false);
        assert_eq!(got, Ok(b"bytes".to_vec()));
        for url in ["https://github.com.evil.test/a", "https://u@github.com/a", "http://github.com/a"] {
            assert!(download(&http, "ghp_x", url, &|| false).is_err());
        }
        let log = std::fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log.matches("ghp_x").count(), 1, "{log}");
        assert_eq!(log.matches("\n--\n").count(), 2, "nothing was asked of a lookalike: {log}");
        assert!(log.find("ghp_x").unwrap() < log.find("objects.test").unwrap());
    }
}
