//! People's pictures: Linear's `avatarUrl`s fetched once into a folder the app keeps, so the UI
//! shows a file and never waits on the network. A person's stored `avatar` is then the file's
//! path; one that couldn't be fetched has none, and the UI shows their initials.

use std::fs;
use std::path::{Path, PathBuf};

use ar_http::{Error, Http, Request};
use ar_tasks::hosted::PulledPerson;

/// The largest picture kept.
const MAX_BYTES: usize = 1 << 20;
/// Pictures fetched in one pull, so a big workspace fills in over a few pulls.
const PER_PULL: usize = 60;
/// Linear's own uploads need the API key; pictures elsewhere (Gravatar, Google, Slack) are public.
const UPLOADS: &str = "uploads.linear.app";

/// Replaces each person's `avatar` (Linear's URL) with the file of their picture in `dir`,
/// fetching those not kept yet, or with `None` when there's none to show.
pub fn keep(http: &Http, key: &str, dir: &Path, people: &mut [PulledPerson]) {
    let mut fetched = 0;
    let mut offline = false;
    for person in people {
        let Some(url) = person.avatar.take().filter(|url| !url.is_empty()) else { continue };
        let file = dir.join(file_name(&person.id, &url));
        if kept(&file) {
            person.avatar = Some(file.to_string_lossy().into_owned());
            continue;
        }
        if offline || fetched >= PER_PULL {
            continue;
        }
        fetched += 1;
        match fetch(http, key, &url) {
            Ok(bytes) => {
                if write(dir, &file, &bytes) {
                    person.avatar = Some(file.to_string_lossy().into_owned());
                }
            }
            Err(Error::Offline(_)) => offline = true,
            Err(Error::Failed(why)) => tracing::debug!("No picture for a Linear person: {why}"),
        }
    }
}

/// The request for a picture: with the key when it's one of Linear's uploads, which refuse
/// anyone else; public otherwise, so the key never goes to another host.
fn request(url: &str, key: &str) -> Option<Request> {
    if !url.starts_with("https://") {
        return None;
    }
    if ar_http::is_at(url, UPLOADS) {
        Some(Request::get(url).authorization(key))
    } else {
        Some(Request::get(url).follow_https_redirects())
    }
}

fn fetch(http: &Http, key: &str, url: &str) -> Result<Vec<u8>, Error> {
    let request = request(url, key).ok_or_else(|| Error::Failed("not an https address".into()))?;
    let (response, bytes) = http.send_bytes(&request)?;
    if !response.ok() {
        return Err(Error::Failed(format!("HTTP {}", response.status)));
    }
    if bytes.len() > MAX_BYTES || !is_image(&bytes) {
        return Err(Error::Failed("not a picture".into()));
    }
    Ok(bytes)
}

fn is_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(&[0xff, 0xd8, 0xff])
        || bytes.starts_with(b"GIF8")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
}

/// A file per person and address: a new picture is a new file.
fn file_name(id: &str, url: &str) -> String {
    let digest = sha1_smol::Sha1::from(format!("{id}\n{url}").as_bytes()).digest().to_string();
    format!("{}.img", &digest[..20])
}

fn kept(file: &Path) -> bool {
    file.metadata().is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn write(dir: &Path, file: &Path, bytes: &[u8]) -> bool {
    let temporary: PathBuf = file.with_extension("part");
    let done =
        fs::create_dir_all(dir).and_then(|()| fs::write(&temporary, bytes)).and_then(|()| fs::rename(&temporary, file));
    if let Err(err) = &done {
        tracing::warn!("Could not keep a Linear picture: {err}");
        let _ = fs::remove_file(&temporary);
    }
    done.is_ok()
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn person(id: &str, url: Option<&str>) -> PulledPerson {
        PulledPerson {
            id: id.into(),
            name: id.into(),
            login: None,
            email: None,
            avatar: url.map(str::to_owned),
            url: None,
            active: true,
            app: false,
            github: None,
        }
    }

    /// A `curl` that logs each request's configuration and answers a PNG for `.png` addresses
    /// and a sign-in page for the rest.
    fn fake(dir: &Path) -> Http {
        let program = dir.join("curl");
        let log = dir.join("log");
        let script = format!(
            "#!/bin/sh\ncat > '{log}.one'\ncat '{log}.one' >> '{log}'\nif grep -q '\\.png\"' '{log}.one'; then printf '\\211PNG\\r\\n\\032\\nxx\\nheaders:{{}}\\n200'; else printf '<html>sign in</html>\\nheaders:{{}}\\n200'; fi\n",
            log = log.display()
        );
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        Http::with_curl(program)
    }

    #[test]
    fn pictures_are_kept_once_with_the_key_only_for_linears_uploads() {
        let dir = tempfile::tempdir().unwrap();
        let http = fake(dir.path());
        let pictures = dir.path().join("pictures");
        let mut people = vec![
            person("grace", Some("https://uploads.linear.app/w/grace.png")),
            person("ada", Some("https://example.test/ada.png")),
            person("linus", Some("https://example.test/linus.html")),
            person("none", None),
        ];
        keep(&http, "lin_api_k", &pictures, &mut people);
        let [grace, ada, linus, none] = &people[..] else { panic!("four people") };
        let bytes = fs::read(grace.avatar.as_ref().unwrap()).unwrap();
        assert!(bytes.starts_with(b"\x89PNG"));
        assert!(Path::new(ada.avatar.as_ref().unwrap()).is_absolute());
        // What isn't a picture, and who has none, show their initials.
        assert_eq!((linus.avatar.as_deref(), none.avatar.as_deref()), (None, None));
        let log = fs::read_to_string(dir.path().join("log")).unwrap();
        assert_eq!(log.matches("Authorization: lin_api_k").count(), 1, "{log}");
        assert!(log.find("Authorization").unwrap() < log.find("ada.png").unwrap());

        // The next pull asks for nothing it has: only the one that failed is tried again.
        let mut again = vec![
            person("grace", Some("https://uploads.linear.app/w/grace.png")),
            person("ada", Some("https://example.test/ada.png")),
        ];
        let before = fs::read_to_string(dir.path().join("log")).unwrap();
        keep(&http, "lin_api_k", &pictures, &mut again);
        assert_eq!(fs::read_to_string(dir.path().join("log")).unwrap(), before);
        assert_eq!(again[0].avatar, people[0].avatar);
    }

    #[test]
    fn only_linears_own_uploads_get_the_key() {
        let with_key = |url: &str| request(url, "lin_api_k").unwrap().authorization;
        assert_eq!(with_key("https://uploads.linear.app/a/b.png").as_deref(), Some("lin_api_k"));
        assert_eq!(with_key("https://uploads.linear.app.evil.test/a.png"), None);
        assert_eq!(with_key("https://example.test/uploads.linear.app/a.png"), None);
        assert_eq!(with_key("https://gravatar.test/a.png?d=uploads.linear.app"), None);
        assert!(request("http://uploads.linear.app/a.png", "k").is_none());
    }

    #[test]
    fn a_name_follows_the_person_and_the_address() {
        assert_eq!(file_name("a", "https://x.test/1.png"), file_name("a", "https://x.test/1.png"));
        assert_ne!(file_name("a", "https://x.test/1.png"), file_name("a", "https://x.test/2.png"));
        assert_ne!(file_name("a", "https://x.test/1.png"), file_name("b", "https://x.test/1.png"));
    }

    #[test]
    fn only_pictures_are_kept() {
        assert!(is_image(b"\x89PNG\r\n\x1a\nrest"));
        assert!(is_image(&[0xff, 0xd8, 0xff, 0xe0]));
        assert!(!is_image(b"<html>sign in</html>"));
        assert!(!is_image(b"{\"errors\":[]}"));
    }
}
