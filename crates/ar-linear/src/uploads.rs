//! Uploading the files a text embeds, before it's sent: Linear gives an address to put each
//! one at (`fileUpload`) and the address it then has. The put goes to another host, without
//! the Linear key.

use std::time::Duration;

use ar_data::Effect;
use ar_data::sync::{Context, Outcome, SyncError};
use ar_http::pace::Pacer;
use ar_http::{Http, Request};
use ar_tasks::FileStore;
use ar_tasks::hosted::files::{self, LocalFile};
use serde_json::{Value, json};

use crate::push::{LIMITED, failure, send_http};
use crate::queries::request;

const FILE_UPLOAD: &str = "mutation FileUpload($contentType: String!, $filename: String!, $size: Int!) {
  fileUpload(contentType: $contentType, filename: $filename, size: $size) {
    success uploadFile { uploadUrl assetUrl headers { key value } }
  }
}";

/// Why a file didn't go up.
enum Stop {
    Done(Outcome),
    Error(SyncError),
}

impl From<SyncError> for Stop {
    fn from(error: SyncError) -> Self {
        Self::Error(error)
    }
}

struct Uploader<'a> {
    http: &'a Http,
    pacer: &'a Pacer,
    key: &'a str,
    ctx: &'a Context<'a>,
}

impl Uploader<'_> {
    fn upload(&self, file: &LocalFile) -> Result<String, Stop> {
        let variables = json!({"contentType": file.media_type, "filename": file.name, "size": file.size});
        let response =
            send_http(self.http, self.pacer, &request("FileUpload", FILE_UPLOAD, &variables, self.key), self.key)?;
        let data: Value = response.json().unwrap_or_default();
        let result = &data["data"]["fileUpload"];
        if !response.ok() || result["success"] != true {
            return Err(match failure(&response, self.key)? {
                Outcome::Rejected { message } => refused(file, &message),
                outcome => Stop::Done(outcome),
            });
        }
        let upload = &result["uploadFile"];
        let https = |value: &Value| value.as_str().filter(|url| url.starts_with("https://")).map(str::to_owned);
        let (Some(put), Some(asset)) = (https(&upload["uploadUrl"]), https(&upload["assetUrl"])) else {
            return Err(Stop::Error(SyncError::Failed("Linear's answer to the upload wasn't understood".into())));
        };
        self.put(file, put, &upload["headers"])?;
        Ok(asset)
    }

    /// Puts the bytes of `file` where Linear said, with the headers it said and no key.
    fn put(&self, file: &LocalFile, url: String, headers: &Value) -> Result<(), Stop> {
        let mut request = Request::upload("PUT", url, &file.path);
        let given: Vec<(&str, &str)> = headers
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|header| Some((header["key"].as_str()?, header["value"].as_str()?)))
            .collect();
        for (name, value) in [("Content-Type", file.media_type), ("Cache-Control", "public, max-age=31536000")] {
            if !given.iter().any(|(given, _)| given.eq_ignore_ascii_case(name)) {
                request = request.header(name, value);
            }
        }
        for (name, value) in given {
            request = request.header(name, value);
        }
        let response = self.http.send_until(&request, &|| self.ctx.is_stopping()).map_err(|error| {
            Stop::Error(match error {
                ar_http::Error::Offline(_) => SyncError::Offline,
                // What curl says may hold the signed address.
                ar_http::Error::Failed(_) => SyncError::Failed(format!("Could not upload {}", file.name)),
            })
        })?;
        match response.status {
            200..300 => Ok(()),
            429 => Err(Stop::Done(Outcome::RetryAfter {
                delay: Duration::from_secs(response.retry_after.unwrap_or(60)),
                message: LIMITED.into(),
            })),
            408 | 425 | 500.. => Err(Stop::Error(SyncError::Failed(format!("Could not upload {}", file.name)))),
            status => Err(refused(file, &format!("HTTP {status}"))),
        }
    }
}

fn refused(file: &LocalFile, why: &str) -> Stop {
    Stop::Done(Outcome::Rejected { message: format!("Linear refused {}: {why}", file.name) })
}

/// Uploads the files the texts of `effect` embed and links them there: the effect as it is
/// then (when it changed), or how it ends without being sent. `allowed` is asked before
/// anything goes up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn upload(
    http: &Http,
    pacer: &Pacer,
    key: &str,
    store: &FileStore,
    effect: &Effect,
    ctx: &Context<'_>,
    allowed: impl Fn() -> Result<Option<Outcome>, SyncError>,
) -> Result<Result<Option<Effect>, Outcome>, SyncError> {
    let sender = Uploader { http, pacer, key, ctx };
    let mut asked = false;
    let uploaded = files::upload(ctx, effect, store, |file| {
        if !asked {
            if let Some(outcome) = allowed()? {
                return Err(Stop::Done(outcome));
            }
            asked = true;
        }
        sender.upload(file)
    });
    match uploaded {
        Ok(effect) => Ok(Ok(effect)),
        Err(files::Failed::Refused(message)) => Ok(Err(Outcome::Rejected { message })),
        Err(files::Failed::Upload(Stop::Done(outcome))) => Ok(Err(outcome)),
        Err(files::Failed::Upload(Stop::Error(error))) => Err(error),
        Err(files::Failed::Missing(why)) => Err(SyncError::Failed(why)),
        Err(files::Failed::Data(error)) => Err(error.into()),
    }
}
