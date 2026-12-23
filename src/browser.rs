//! Opening a page in the user's browser from any thread.
//!
//! It goes through GPUI (`App::open_url`), which on Wayland asks the
//! compositor for an activation token from the user's click and hands it to
//! the browser. Without one, the page loads in a window that stays behind.

use std::sync::OnceLock;

use gpui::App;

/// Where the app's thread takes the pages to open from, once the app runs.
static PAGES: OnceLock<async_channel::Sender<String>> = OnceLock::new();

pub fn init(cx: &App) {
    let (sender, pages) = async_channel::unbounded::<String>();
    if PAGES.set(sender).is_err() {
        return;
    }
    cx.spawn(async move |cx| {
        while let Ok(url) = pages.recv().await {
            cx.update(|cx| cx.open_url(&url));
        }
    })
    .detach();
}

/// Opens `url` in the user's browser and brings it to the front.
pub fn open(url: &str) -> Result<(), ar_oauth::Error> {
    if ar_oauth::test_browser().is_none()
        && let Some(pages) = PAGES.get()
        && pages.try_send(url.to_owned()).is_ok()
    {
        return Ok(());
    }
    ar_oauth::open_in_browser(url)
}
