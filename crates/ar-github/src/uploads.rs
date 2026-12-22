//! Uploading the files a text embeds, before it's sent: the upload GitHub's own CLI uses
//! (`gh … --attach`), which isn't in the REST docs. It takes a repository and a file and knows
//! nothing of pull requests, so texts of issues go through it unchanged. An upload can't be
//! undone.

use std::fmt::Write as _;
use std::time::Duration;

use ar_data::sync::{Outcome, SyncError};
use ar_http::{Request, Response};
use ar_tasks::hosted::files::{LocalFile, no_write};

use crate::push::{LIMITED, Sender, Stop, rejected};
use crate::{API, Failure};

const UPLOADS: &str = "https://uploads.github.com/user-attachments/assets";

/// A repository to upload to.
pub(crate) struct UploadRepo {
    pub id: u64,
    pub scope: String,
}

/// `text` as a query's value holds it.
fn encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

impl Sender<'_> {
    fn answer(&self, request: Request) -> Result<Response, Stop> {
        let stop = || self.ctx.is_stopping();
        let response = self.connector.send_until(self.token, request, &stop).map_err(|failure| match failure {
            Failure::Rejected(_) => Stop::Error(SyncError::NeedsSignIn),
            Failure::Unreachable(ar_http::Error::Offline(_)) => Stop::Error(SyncError::Offline),
            Failure::Unreachable(error) => Stop::Error(SyncError::Failed(error.to_string())),
            Failure::RateLimited(delay) => Stop::Done(Outcome::RetryAfter { delay, message: LIMITED.into() }),
        })?;
        if response.status == 429 {
            let delay = Duration::from_secs(response.retry_after.unwrap_or(60));
            return Err(Stop::Done(Outcome::RetryAfter { delay, message: LIMITED.into() }));
        }
        if response.status >= 500 || matches!(response.status, 408 | 425) {
            let reason = response.reason(self.token);
            return Err(Stop::Error(SyncError::Failed(format!("GitHub answered: {reason}"))));
        }
        Ok(response)
    }

    /// The repository `scope` (`owner/name`), if the account can attach files there.
    pub(crate) fn upload_repo(&self, scope: &str) -> Result<UploadRepo, Stop> {
        let response = self.answer(Request::get(format!("{API}/repos/{scope}")))?;
        if matches!(response.status, 403 | 404) {
            return Err(rejected(no_write(scope)));
        }
        let repo = response.json().ok().filter(|_| response.ok());
        let Some(repo) = repo else {
            return Err(rejected(response.reason(self.token)));
        };
        if repo["permissions"]["push"] == false {
            return Err(rejected(no_write(scope)));
        }
        let Some(id) = repo["id"].as_u64() else {
            return Err(Stop::Error(SyncError::Failed(
                "GitHub's answer about the repository wasn't understood".into(),
            )));
        };
        Ok(UploadRepo { id, scope: scope.to_owned() })
    }

    /// Uploads `file` to `repo` and gives its address.
    pub(crate) fn upload_file(&self, repo: &UploadRepo, file: &LocalFile) -> Result<String, Stop> {
        let url = format!(
            "{UPLOADS}?name={}&content_type={}&repository_id={}",
            encoded(&file.name),
            encoded(file.media_type),
            repo.id
        );
        let request = Request::upload("POST", url, &file.path).header("Content-Type", "application/octet-stream");
        let response = self.answer(request)?;
        if !response.ok() {
            let reason = response.reason(self.token);
            return Err(match response.status {
                // Without write access there's no such address.
                403 | 404 => rejected(no_write(&repo.scope)),
                _ => rejected(format!("GitHub refused {}: {reason}", file.name)),
            });
        }
        let url = response.json().ok().and_then(|answer| answer["url"].as_str().map(str::to_owned));
        url.filter(|url| url.starts_with("https://"))
            .ok_or_else(|| Stop::Error(SyncError::Failed("GitHub's answer to the upload wasn't understood".into())))
    }
}
