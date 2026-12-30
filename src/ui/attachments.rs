//! Files added to what's written, and how they show. The message box and a
//! ticket's texts (the new task dialog, its description and its comment box)
//! take them the same ways: picked with the + button, pasted (a screenshot on
//! the clipboard, or copied files) or dropped. Images show as images, videos
//! as a still with a play mark, other files as chips that open with the
//! system's app.
//!
//! A ticket's text embeds its files with links ([`ar_tasks::files`]): in an
//! editor each is a chip, and on the ticket's page each shows where it's
//! placed ([`task_text`]).

use ar_tasks::FileStore;
use ar_tasks::hosted::files::HostedFiles;
use ar_tasks::hosted::images;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ar_video::{Still, Stills, Tools};

use gpui::{
    AnyElement, App, Asset, ClipboardEntry, ClipboardItem, Context, Div, ElementId, ImageFormat,
    InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _, PathPromptOptions, RenderOnce, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{InlineToken, InlineTokenContext, InputContent, TextareaState};
use gpui_component::text::{MarkdownExtensions, TextView};
use gpui_component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};

use super::lightbox::{self, Picture};
use super::outcomes::{Outcome, say};
use crate::ui::icons::{IconName, icon};
use crate::ui::sizes::{IconSize, SizeExt as _, Text};
use ar_agents::Image;
use ar_agents::transcript::pasted_paths;
use ar_tasks::TaskFile;
use ar_tasks::files::{self, Staged};

/// How wide and tall an image in a ticket's text shows, at most.
const IMAGE_WIDTH: f32 = 560.;
const IMAGE_HEIGHT: f32 = 420.;
/// A video's box, whatever the video's shape: 16:9, so nothing moves when its still comes.
const VIDEO_SIZE: (f32, f32) = (IMAGE_WIDTH, IMAGE_WIDTH * 9. / 16.);
/// The round mark over a video that says it plays.
const PLAY_MARK: f32 = 52.;

/// What the clipboard holds to attach.
#[derive(Debug, PartialEq)]
pub enum Clipped {
    /// An image, such as a screenshot.
    Image(Image),
    /// A file, copied, or pasted as its path.
    Path(PathBuf),
}

/// What a paste brings, from one read of the clipboard.
#[derive(Debug, PartialEq)]
pub enum Pasted {
    /// Images and files to attach.
    Files(Vec<Clipped>),
    /// Something for the text box to paste itself.
    Text,
    /// Nothing. The paste must stop here: the text box would read the clipboard
    /// twice more, each time waiting as long for an app that doesn't answer.
    Nothing,
}

/// A read that takes this long and brings nothing was given up on: GPUI waits
/// 4 s for each type the app copied from offers, and says there's nothing at
/// once when none is offered.
const GAVE_UP: Duration = Duration::from_secs(3);

/// Reads the clipboard for a paste. What was copied but can't be read is said
/// and logged here.
pub fn clipboard(cx: &mut App) -> Pasted {
    let started = Instant::now();
    let item = cx.read_from_clipboard();
    let waited = started.elapsed();
    if let Some(why) = unread(item.as_ref(), waited) {
        tracing::warn!("Could not read the clipboard to paste, after {waited:.1?}: {why}");
        say(Outcome::warning("Could not read what you copied. Copy it again."), cx);
        return Pasted::Nothing;
    }
    item.as_ref().map_or(Pasted::Nothing, pasted)
}

/// Why `item`, read in `waited`, isn't what was copied, as far as GPUI tells:
/// it gives nothing both for an empty clipboard and for one it couldn't read,
/// and never the types offered.
fn unread(item: Option<&ClipboardItem>, waited: Duration) -> Option<String> {
    let Some(item) = item else {
        return (waited >= GAVE_UP).then(|| "the app copied from didn't answer".to_owned());
    };
    match item.entries.as_slice() {
        [ClipboardEntry::Image(image)] if image.bytes.is_empty() => {
            Some(format!("the app copied from offered {} and sent 0 bytes", image.format.mime_type()))
        }
        _ => None,
    }
}

/// The images and files in `item`, else it's for the text box.
fn pasted(item: &ClipboardItem) -> Pasted {
    let mut clipped = Vec::new();
    for entry in &item.entries {
        match entry {
            ClipboardEntry::Image(image) => {
                if let Some(media_type) = media_type(image.format) {
                    let data = Image { media_type, data: image.bytes.clone() };
                    clipped.push(Clipped::Image(data));
                }
            }
            ClipboardEntry::ExternalPaths(external) => {
                clipped.extend(external.paths().iter().cloned().map(Clipped::Path));
            }
            ClipboardEntry::String(text) => {
                let text = text.text();
                let paths = pasted_paths(text).or_else(|| pasted_images(text)).unwrap_or_default();
                clipped.extend(paths.into_iter().map(Clipped::Path));
            }
        }
    }
    if clipped.is_empty() { Pasted::Text } else { Pasted::Files(clipped) }
}

/// The images in pasted text that is only absolute paths to image files that
/// exist, one per line; `None` for any other text. Copying a file in a file
/// manager offers its plain path as the text, which is all GPUI reads of it on
/// Wayland.
fn pasted_images(text: &str) -> Option<Vec<PathBuf>> {
    let paths: Vec<PathBuf> = text.lines().filter(|line| !line.is_empty()).map(PathBuf::from).collect();
    let images = |path: &PathBuf| path.is_absolute() && is_image(path);
    // The names first: most text is ruled out without looking at the disk.
    (!paths.is_empty() && paths.iter().all(images) && paths.iter().all(|path| path.is_file())).then_some(paths)
}

/// Asks for files to attach, then hands them to `then`.
pub fn pick<T: 'static>(
    window: &mut Window,
    cx: &mut Context<T>,
    then: impl FnOnce(&mut T, Vec<PathBuf>, &mut Window, &mut Context<T>) + 'static,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: true,
        prompt: Some("Attach".into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(paths))) = picked.await else { return };
        let _ = this.update_in(cx, |this, window, cx| then(this, paths, window, cx));
    })
    .detach();
}

/// Whether the file at `path` is an image the app shows, by its name.
pub fn is_image(path: &Path) -> bool {
    files::shows_as_image(files::media_type(&path.to_string_lossy()))
}

/// The media type agents know an image of `format` by, if they accept it.
pub fn media_type(format: ImageFormat) -> Option<&'static str> {
    let media_type = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::Gif => "image/gif",
        ImageFormat::Webp => "image/webp",
        _ => return None,
    };
    debug_assert!(Image::MEDIA_TYPES.contains(&media_type));
    Some(media_type)
}

/// An image's tile, cut to `width` by `height`; clicking it opens it full size.
pub fn image_tile(
    id: impl Into<ElementId>,
    path: &Path,
    gallery: Arc<[Picture]>,
    width: f32,
    height: f32,
    cx: &App,
) -> impl IntoElement {
    let open = path.to_path_buf();
    div()
        .id(id)
        .flex_none()
        .cursor_pointer()
        .rounded_lg()
        .overflow_hidden()
        .border_1()
        .border_color(cx.theme().border)
        .on_click(move |_, window, cx| lightbox::open_file(&open, &gallery, window, cx))
        .child(img(path.to_path_buf()).w(px(width)).h(px(height)).object_fit(ObjectFit::Cover))
}

/// An image's width and height in pixels, if it has them.
type ImageSize = Option<(f32, f32)>;

/// The size of the image at `path` in pixels, read once from its header.
fn image_size(path: &Path) -> ImageSize {
    static SIZES: LazyLock<Mutex<HashMap<PathBuf, ImageSize>>> = LazyLock::new(Mutex::default);
    let mut sizes = SIZES.lock().unwrap_or_else(PoisonError::into_inner);
    *sizes.entry(path.to_path_buf()).or_insert_with(|| {
        #[allow(clippy::cast_precision_loss)]
        imagesize::size(path).ok().map(|size| (size.width as f32, size.height as f32))
    })
}

/// How big an image of `size` shows in a text: as it is, or smaller to fit.
fn fit(size: Option<(f32, f32)>) -> (f32, f32) {
    let Some((width, height)) = size.filter(|(width, height)| *width > 0. && *height > 0.) else {
        return (IMAGE_WIDTH, IMAGE_HEIGHT / 2.);
    };
    let scale = (IMAGE_WIDTH / width).min(IMAGE_HEIGHT / height).min(1.);
    (width * scale, height * scale)
}

/// An image shown where it's placed in a text, as wide as it is up to a
/// limit; clicking it opens it full size.
pub(crate) fn inline_image(
    id: impl Into<ElementId>,
    path: &Path,
    name: &str,
    gallery: Arc<[Picture]>,
    cx: &App,
) -> AnyElement {
    if !path.is_file() {
        return file_chip(id, path, name, None, gallery, cx);
    }
    image_frame(id, fit(image_size(path)), cx)
        .on_click({
            let open = path.to_path_buf();
            move |_, window, cx| {
                cx.stop_propagation();
                lightbox::open_file(&open, &gallery, window, cx);
            }
        })
        .child(img(path.to_path_buf()).size_full().object_fit(ObjectFit::Contain))
        .into_any_element()
}

/// An inline image's frame: this wide and tall, or in the same shape and narrower where there's
/// less room.
fn image_frame(id: impl Into<ElementId>, (width, height): (f32, f32), cx: &App) -> Stateful<Div> {
    let mut frame = div()
        .id(id)
        .cursor_pointer()
        .rounded_lg()
        .overflow_hidden()
        .border_1()
        .border_color(cx.theme().border)
        .w(px(width))
        .max_w_full();
    frame.style().aspect_ratio = Some(width / height);
    frame
}

/// The picture at `path` fitted into its frame, which must be `relative`. Laid out in the flow,
/// a picture of another shape would take its own height and be cut off.
fn fitted(path: PathBuf, fit: ObjectFit) -> impl IntoElement {
    img(path).absolute().top_0().left_0().size_full().object_fit(fit)
}

/// The still of the video at a path, made in the background.
struct VideoStill;

impl Asset for VideoStill {
    type Source = PathBuf;
    type Output = Option<Still>;

    fn load(path: Self::Source, _: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        static STILLS: LazyLock<Arc<Stills>> =
            LazyLock::new(|| Arc::new(Stills::new(ar_store::settings::cache_dir().join("video-stills"))));
        async move {
            let (sent, made) = async_channel::bounded(1);
            // A thread of its own: it waits its turn, then on ffmpeg.
            std::thread::spawn(move || {
                let still = STILLS
                    .still(&path, Tools::find().as_ref())
                    .inspect_err(|err| tracing::debug!("No still of {}: {err}", path.display()));
                let _ = sent.send_blocking(still.ok());
            });
            made.recv().await.ok().flatten()
        }
    }
}

/// A video shown where it's placed in a text: its still with a play mark and its length, in a
/// box that's the same before there is one. A click opens it in the system's player.
#[derive(IntoElement)]
struct VideoBox {
    id: ElementId,
    path: PathBuf,
    name: SharedString,
    size: (f32, f32),
}

impl RenderOnce for VideoBox {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let made = window.use_asset::<VideoStill>(&self.path, cx);
        // Without a still, once it's known there's none, the box says which video it is.
        let unnamed = matches!(made, Some(None)).then(|| self.name.clone());
        let still = made.flatten();
        let theme = cx.theme();
        let mark = theme.popover.opacity(0.94).blend(theme.overlay);
        let ring = theme.ring;
        let group = SharedString::from(format!("video {:?}", self.id));
        let length = still.as_ref().and_then(|still| still.probe.seconds).map(ar_video::length_label);
        let open = self.path;
        image_frame(self.id, self.size, cx)
            .group(group.clone())
            .relative()
            .role(gpui::Role::Button)
            .aria_label(SharedString::from(format!("Play {}", self.name)))
            .tab_index(0)
            .hover(move |style| style.border_color(ring))
            .focus_visible(move |style| style.border_color(ring))
            .bg(cx.theme().secondary)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_with_system(&open);
            })
            .when_some(still, |frame, still| frame.child(fitted(still.path, ObjectFit::Contain)))
            .child(
                div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(
                    div()
                        .size(px(PLAY_MARK))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(mark)
                        .border_1()
                        .border_color(cx.theme().border)
                        .group_hover(group, move |style| style.border_color(ring))
                        .child(icon(IconName::Play, IconSize::Lg).text_color(cx.theme().popover_foreground)),
                ),
            )
            .when_some(unnamed, |frame, name| {
                frame.child(
                    div()
                        .absolute()
                        .left_3()
                        .right_3()
                        .bottom_2()
                        .truncate()
                        .text(Text::Sm, cx)
                        .text_color(cx.theme().muted_foreground)
                        .child(name),
                )
            })
            .when_some(length, |frame, length| {
                frame.child(
                    div()
                        .absolute()
                        .right_2()
                        .bottom_2()
                        .px_1p5()
                        .rounded_md()
                        .bg(mark)
                        .text(Text::Xs, cx)
                        .text_color(cx.theme().popover_foreground)
                        .child(SharedString::from(length)),
                )
            })
    }
}

/// What a text shows from a host, by address: the size its tag gives, and whether it's written
/// as a video is.
pub(crate) type HostShown = HashMap<String, ((Option<u32>, Option<u32>), bool)>;

/// A file a text embeds, shown where it is: an image or a video as itself, another file as its
/// chip. `path` is where it is here, and `size` its size in bytes, if known.
pub(crate) fn embedded(
    id: ElementId,
    embed: files::Embed,
    path: &Path,
    host: &HostShown,
    size: Option<u64>,
    gallery: Arc<[Picture]>,
    cx: &App,
) -> AnyElement {
    if let Some((size, video)) = host.get(&embed.link).copied() {
        return HostMedia { id, url: embed.link, name: embed.name, size, video, gallery }.into_any_element();
    }
    match files::media(&embed.link) {
        Some(files::Media::Video) if path.is_file() => {
            VideoBox { id, path: path.to_path_buf(), name: embed.name.into(), size: VIDEO_SIZE }.into_any_element()
        }
        Some(files::Media::Image) => inline_image(id, path, &embed.name, gallery, cx),
        _ if embed.image => inline_image(id, path, &embed.name, gallery, cx),
        _ => file_chip(id, path, &embed.name, size, gallery, cx),
    }
}

/// An image or video someone else put in a text on a host, drawn from the copy fetched in the
/// background. Until there's one, its place is kept by a box that opens its address: of the
/// size its `<img>` tag gives, else one it's then fitted into until the page is opened again,
/// so nothing moves.
#[derive(IntoElement)]
struct HostMedia {
    id: ElementId,
    url: String,
    name: String,
    /// The width and height its tag gives.
    size: (Option<u32>, Option<u32>),
    /// Written as a video is: only its copy says what it is.
    video: bool,
    gallery: Arc<[Picture]>,
}

impl RenderOnce for HostMedia {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let copy = host_copy(&self.url, cx);
        let missing = copy.is_none();
        let key = SharedString::from(format!("{:?} {}", self.id, self.url));
        let reserved = *window.use_keyed_state(key, cx, |_, _| missing).read(cx);
        let video =
            copy.as_ref().is_some_and(|path| files::media(&path.to_string_lossy()) == Some(files::Media::Video));
        #[allow(clippy::cast_precision_loss)]
        let given = match self.size {
            (Some(width), Some(height)) => Some(fit(Some((width as f32, height as f32)))),
            _ => None,
        };
        // The box a video or an image not here yet starts with.
        let guessed = if self.video { VIDEO_SIZE } else { fit(None) };
        let size = given.unwrap_or_else(|| match &copy {
            Some(path) if !reserved => {
                if video {
                    VIDEO_SIZE
                } else {
                    fit(image_size(path))
                }
            }
            _ => guessed,
        });
        let name = SharedString::from(self.name);
        match copy {
            Some(path) if video => VideoBox { id: self.id, path, name, size }.into_any_element(),
            Some(path) => {
                let gallery = self.gallery;
                let open = path.clone();
                image_frame(self.id, size, cx)
                    .role(gpui::Role::Image)
                    .aria_label(name)
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        lightbox::open_file(&open, &gallery, window, cx);
                    })
                    // In a box whose size was guessed, a small image isn't blown up to fill it.
                    .relative()
                    .child(fitted(path, if given.is_some() { ObjectFit::Contain } else { ObjectFit::ScaleDown }))
                    .into_any_element()
            }
            None => {
                let url = self.url;
                let mark = if self.video { IconName::Video } else { IconName::Image };
                image_frame(self.id, size, cx)
                    .role(gpui::Role::Link)
                    .aria_label(SharedString::from(format!("Open {name}")))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(cx.theme().secondary)
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                    .child(icon(mark, IconSize::Lg).text_color(cx.theme().muted_foreground))
                    .into_any_element()
            }
        }
    }
}

/// The copy here of the host's image or video at `url`, if there's one.
fn host_copy(url: &str, cx: &App) -> Option<PathBuf> {
    crate::tasks::hosted_files(cx).path(url, &FileStore::app()).filter(|path| path.is_file())
}

/// The copies of the hosts' images `text` shows, for the lightbox.
pub(crate) fn host_pictures(text: &str, cx: &App) -> Vec<Picture> {
    images::shown(text)
        .iter()
        .filter_map(|image| host_copy(&image.url, cx))
        .filter(|path| files::media(&path.to_string_lossy()) == Some(files::Media::Image))
        .map(|path| Picture::file(&path))
        .collect()
}

/// What `text` shows from hosts, by address.
pub(crate) fn host_shown(text: &str) -> HostShown {
    images::shown(text).into_iter().map(|image| (image.url, (image.size, image.video))).collect()
}

/// What Markdown draws hosts' images from: their copies, never the network.
#[derive(Clone)]
pub(crate) struct HostSources(Arc<HostedFiles>);

impl HostSources {
    pub fn of(cx: &App) -> Self {
        Self(crate::tasks::hosted_files(cx))
    }

    /// The source of the image at `uri`, if it's a host's. Without a copy it's drawn from
    /// nothing, which shows as its name.
    pub fn source(&self, uri: &str) -> Option<gpui::ImageSource> {
        images::image_host(uri)?;
        Some(gpui::ImageSource::from(self.0.path(uri, &FileStore::app()).unwrap_or_default()))
    }
}

/// A file's icon, name and size. Images preview in the gallery, and other
/// files open with the system's app. The folder button shows where it lives.
pub(crate) fn file_chip(
    id: impl Into<ElementId>,
    path: &Path,
    name: &str,
    size: Option<u64>,
    gallery: Arc<[Picture]>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let id = id.into();
    let present = path.is_file();
    let size = size.or_else(|| std::fs::metadata(path).ok().map(|meta| meta.len()));
    let open = path.to_path_buf();
    let reveal = path.to_path_buf();
    h_flex()
        .id(id.clone())
        .flex_none()
        .max_w(px(360.))
        .gap_2()
        .pl_2()
        .pr_1()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .bg(theme.secondary)
        .text(Text::Sm, cx)
        .when(present, |chip| {
            chip.cursor_pointer().hover(|style| style.bg(theme.secondary_hover)).on_click(move |_, window, cx| {
                cx.stop_propagation();
                lightbox::open_attachment(&open, &gallery, window, cx);
            })
        })
        .child(icon(file_icon(path), IconSize::Md).flex_none().text_color(theme.muted_foreground))
        .child(div().min_w_0().truncate().text_color(theme.foreground).child(SharedString::from(name.to_owned())))
        .child(div().flex_none().text(Text::Xs, cx).text_color(theme.muted_foreground).child(match (present, size) {
            (false, _) => SharedString::from("missing"),
            (true, Some(size)) => files::size_label(size).into(),
            (true, None) => SharedString::default(),
        }))
        .when(present, |chip| {
            chip.child(
                Button::new(ElementId::NamedChild(Arc::new(id), "reveal".into()))
                    .icon(icon(IconName::FolderOpen, IconSize::Sm))
                    .ghost()
                    .small()
                    .tooltip("Show in folder")
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.reveal_path(&reveal);
                    }),
            )
        })
        .into_any_element()
}

/// The icon of a file like the one at `path`.
pub fn file_icon(path: &Path) -> IconName {
    let media_type = files::media_type(&path.to_string_lossy());
    if files::shows_as_image(media_type) {
        IconName::Image
    } else if media_type.starts_with("video/") {
        IconName::Video
    } else if media_type.starts_with("text/") || media_type == "application/pdf" {
        IconName::FileText
    } else {
        IconName::File
    }
}

/// A ticket's text, its description, a comment or its outcome: Markdown, with
/// each file it embeds on a line of its own shown there (an image or a video as
/// itself, another file as its chip), found from `dir`, the ticket's folder. `files` are the
/// ticket's, for their sizes.
pub fn task_text(id: &str, text: &str, dir: &Path, files: &[TaskFile], cx: &App) -> AnyElement {
    // What it shows from a host is drawn from the copy here.
    let text = &crate::tasks::hosted_files(cx).localize(text, &FileStore::app(), &[dir.to_path_buf()]);
    let mut parts = v_flex().gap_2().min_w_0();
    for (number, part) in sections_of(text).into_iter().enumerate() {
        let part_id = format!("{id}-{number}");
        parts = match part {
            Part::Text(text) => parts.child(plain_task_text(&part_id, &text, dir, files, cx)),
            Part::Section { title, body } => parts.child(CollapsedSection {
                id: SharedString::from(part_id),
                title,
                body,
                dir: dir.to_path_buf(),
                files: files.to_vec(),
            }),
        };
    }
    parts.into_any_element()
}

/// A Linear collapsible section: a row with a chevron and the title, closed
/// until clicked, then its body as the ticket's text.
#[derive(IntoElement)]
struct CollapsedSection {
    id: SharedString,
    title: String,
    body: String,
    dir: PathBuf,
    files: Vec<TaskFile>,
}

impl RenderOnce for CollapsedSection {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let open = window.use_keyed_state(SharedString::from(format!("{}-open", self.id)), cx, |_, _| false);
        let shown = *open.read(cx);
        let theme = cx.theme();
        v_flex()
            .gap_1()
            .min_w_0()
            .child(
                h_flex()
                    .id(SharedString::from(format!("{}-toggle", self.id)))
                    .gap_1()
                    .items_center()
                    .cursor_pointer()
                    .text_color(theme.foreground)
                    .aria_label(SharedString::from(self.title.clone()))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        open.update(cx, |open, cx| {
                            *open = !*open;
                            cx.notify();
                        });
                    })
                    .child(
                        icon(if shown { IconName::ChevronDown } else { IconName::ChevronRight }, IconSize::Sm)
                            .text_color(theme.muted_foreground),
                    )
                    .child(div().min_w_0().truncate().child(SharedString::from(self.title.clone()))),
            )
            .when(shown, |section| {
                section.child(div().pl_4().min_w_0().child(task_text(
                    &format!("{}-body", self.id),
                    &self.body,
                    &self.dir,
                    &self.files,
                    cx,
                )))
            })
    }
}

/// A part of a ticket's text, outside or inside a collapsible section.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Text(String),
    Section { title: String, body: String },
}

/// `text` split at Linear's collapsible sections: `+++ Title`, the body and
/// a closing `+++` line (or `>>> Title` … `>>>`, as Linear's MCP writes
/// them). An unclosed one runs to the end. Lines in a code block are left
/// alone. The text is only read, never changed.
pub(crate) fn sections_of(text: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut plain = String::new();
    let mut open: Option<(String, &str, String)> = None;
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let bare = line.trim_end();
        let trimmed = bare.trim_start();
        let ticks = trimmed.chars().take_while(|c| matches!(c, '`' | '~')).count();
        if ticks >= 3 {
            let mark = trimmed.chars().next().unwrap_or('`');
            match fence {
                None => fence = Some((mark, ticks)),
                Some((open_mark, open_ticks))
                    if open_mark == mark && ticks >= open_ticks && trimmed[ticks..].trim().is_empty() =>
                {
                    fence = None;
                }
                Some(_) => {}
            }
        } else if fence.is_none() {
            if let Some((_, closer, _)) = open.as_ref() {
                if bare == *closer {
                    if let Some((title, _, body)) = open.take() {
                        parts.push(Part::Section { title, body });
                    }
                    continue;
                }
            } else {
                for marker in ["+++", ">>>"] {
                    let title = bare.strip_prefix(marker).filter(|rest| rest.starts_with(' ')).map(str::trim);
                    if let Some(title) = title.filter(|title| !title.is_empty()) {
                        if !plain.is_empty() {
                            parts.push(Part::Text(std::mem::take(&mut plain)));
                        }
                        open = Some((title.to_owned(), marker, String::new()));
                        break;
                    }
                }
                if open.is_some() {
                    continue;
                }
            }
        }
        match open.as_mut() {
            Some((_, _, body)) => body.push_str(line),
            None => plain.push_str(line),
        }
    }
    if let Some((title, _, body)) = open {
        parts.push(Part::Section { title, body });
    }
    if !plain.is_empty() {
        parts.push(Part::Text(plain));
    }
    parts
}

/// Markdown with its embedded files, without sections.
fn plain_task_text(id: &str, text: &str, dir: &Path, files: &[TaskFile], cx: &App) -> AnyElement {
    let mut gallery = ticket_images(dir, files).to_vec();
    gallery.extend(host_pictures(text, cx));
    let gallery: Arc<[Picture]> = gallery.into();
    let host = host_shown(text);
    let mut blocks = v_flex().gap_2().min_w_0();
    for (number, block) in blocks_of(text).into_iter().enumerate() {
        let block_id = SharedString::from(format!("{id}-{number}"));
        blocks = match block {
            Block::Text(text) => blocks.child(markdown(block_id, &text, dir, gallery.clone(), cx)),
            Block::Files(embeds) => blocks.child(h_flex().flex_wrap().items_start().gap_2().children(
                embeds.into_iter().enumerate().map(|(index, embed)| {
                    let path = files::resolve(dir, &embed.link);
                    let id = ElementId::NamedInteger(block_id.clone(), index as u64);
                    let size = files.iter().find(|file| file.id == embed.file()).map(|file| file.size);
                    embedded(id, embed, &path, &host, size, gallery.clone(), cx)
                }),
            )),
        };
    }
    blocks.into_any_element()
}

/// Images shared by the ticket's description, comments and Attachments section.
pub(super) fn ticket_images(dir: &Path, files: &[TaskFile]) -> Arc<[Picture]> {
    files
        .iter()
        .filter(|file| file.is_image())
        .filter_map(|file| {
            let path = files::resolve(dir, &file.link());
            path.is_file().then(|| Picture::file(&path))
        })
        .collect()
}

/// Markdown whose links and images to the ticket's files lead to them in `dir`,
/// and whose ticket and review references open them.
fn markdown(id: SharedString, text: &str, dir: &Path, gallery: Arc<[Picture]>, cx: &App) -> TextView {
    let hosted = HostSources::of(cx);
    let images = dir.to_path_buf();
    let links = dir.to_path_buf();
    let text = crate::ui::chat::link_references(text, &crate::tasks::hosted_keys(cx));
    let mentions = super::mentions::MentionPlugin { id: id.clone().into() };
    let view = TextView::markdown(id, SharedString::from(text))
        .markdown_extensions(MarkdownExtensions::default().parser_revision(1).plugin(mentions));
    crate::ui::chat::task_text_links(view)
        .image_source({
            move |uri| match files::split_link(uri.as_ref()) {
                Some(_) => gpui::ImageSource::from(files::resolve(&images, uri.as_ref())),
                None => hosted.source(uri.as_ref()).unwrap_or_else(|| gpui::ImageSource::from(uri.clone())),
            }
        })
        .on_link_click(move |url, _, window, cx| {
            if crate::ui::chat::open_internal(url, window, cx) {
                return;
            }
            match files::split_link(url) {
                Some(_) => lightbox::open_attachment(&files::resolve(&links, url), &gallery, window, cx),
                None => cx.open_url(url),
            }
        })
}

/// A part of a ticket's text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Block {
    Text(String),
    /// Lines that are each one embedded file, in a row.
    Files(Vec<files::Embed>),
}

/// `text` in blocks: its Markdown, and the files it embeds outside code,
/// each where it is: an `![…]` anywhere, another link alone on its line, or
/// among only links to images and videos there (a link inside a sentence stays
/// a link).
pub(crate) fn blocks_of(text: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut at = 0;
    let push_text = |blocks: &mut Vec<Block>, part: &str| match blocks.last_mut() {
        // Space between files keeps them in a row.
        Some(Block::Files(_)) if part.trim().is_empty() => {}
        Some(Block::Text(text)) => text.push_str(part),
        // Text after files starts on its first line that isn't blank.
        _ => {
            let blank = &part[..part.len() - part.trim_start().len()];
            let from = blank.rfind('\n').map_or(0, |at| at + 1);
            blocks.push(Block::Text(part[from..].to_owned()));
        }
    };
    let mut embeds = files::shown_media(text);
    // A host's images and videos too. One in a table or a link stays with the Markdown around it.
    embeds.extend(images::shown(text).into_iter().filter_map(|image| {
        let line = &text[text[..image.range.start].rfind('\n').map_or(0, |at| at + 1)..image.range.start];
        let inside = line.trim_start().starts_with('|') || line.ends_with('[');
        (!inside).then_some(files::Embed { range: image.range, name: image.name, link: image.url, image: true })
    }));
    embeds.sort_by_key(|embed| embed.range.start);
    let lines = files::media_lines(text);
    for embed in embeds {
        if !(embed.image || lines.contains(&embed.range) || files::alone_on_line(text, &embed.range)) {
            continue;
        }
        push_text(&mut blocks, &text[at..embed.range.start]);
        at = embed.range.end;
        match blocks.last_mut() {
            Some(Block::Files(row)) => row.push(embed),
            _ => blocks.push(Block::Files(vec![embed])),
        }
    }
    push_text(&mut blocks, &text[at..]);
    blocks.retain(|block| !matches!(block, Block::Text(text) if text.trim().is_empty()));
    blocks
}

/// The chip a file embedded in a text being written stands for, named
/// `file:<path>`: what the text holds is its link.
fn file_token(embed: &str, name: &str, path: &Path) -> InlineToken {
    InlineToken::new(format!("file:{}", path.display()), embed.to_owned()).with_label(name.to_owned())
}

/// `text` with the files it embeds as chips: each found in the first of
/// `dirs` that has it (a draft's folder, then the ticket's), and each of
/// `hosted`'s addresses with its copy.
pub fn editor_content(text: &str, dirs: &[PathBuf], hosted: &HostedFiles) -> InputContent {
    let mut content = InputContent::new(text.to_owned());
    // Its mentions, as the chips they were.
    for mention in ar_tasks::mentions::find(text) {
        let name = mention.label.trim_start_matches('@').to_owned();
        let token = super::mentions::token(&mention.party, &name);
        if let Ok(with) = content.clone().with_token(mention.range, token) {
            content = with;
        }
    }
    for embed in files::embeds(text) {
        let path = dirs
            .iter()
            .map(|dir| files::resolve(dir, &embed.link))
            .find(|path| path.exists())
            .unwrap_or_else(|| dirs.last().map_or_else(PathBuf::new, |dir| files::resolve(dir, &embed.link)));
        let token = file_token(&text[embed.range.clone()], &embed.name, &path);
        content = match content.clone().with_token(embed.range, token) {
            Ok(with) => with,
            Err(_) => content,
        };
    }
    let store = FileStore::app();
    for embed in hosted.embeds(text) {
        let Some(path) = hosted.path(&embed.link, &store) else { continue };
        let token = file_token(&text[embed.range.clone()], &embed.name, &path);
        if let Ok(with) = content.clone().with_token(embed.range, token) {
            content = with;
        }
    }
    content
}

/// Puts the cursor at the end of the text, as when going on with it.
pub fn cursor_to_end(input: &mut TextareaState, window: &mut Window, cx: &mut Context<TextareaState>) {
    let last_line = input.value().matches('\n').count();
    let position = gpui_component::input::Position::new(u32::try_from(last_line).unwrap_or(u32::MAX), u32::MAX);
    input.set_cursor_position(position, window, cx);
}

/// Puts `staged` files into the text at its cursor, each a chip on a line of its own.
pub fn insert_files(
    input: &mut TextareaState,
    staged: &[Staged],
    window: &mut Window,
    cx: &mut Context<TextareaState>,
) {
    for file in staged {
        let before = input.value();
        let cursor = input.cursor();
        if cursor > 0 && !before[..cursor].ends_with('\n') {
            input.insert("\n", window, cx);
        }
        let embed = file.embed();
        if let Err(err) = input.replace_with_token(file_token(&embed, &file.name, &file.path), window, cx) {
            tracing::warn!("Could not add {} to the text: {err:?}", file.name);
            input.insert(embed, window, cx);
        }
        let after = input.value();
        if !after[input.cursor()..].starts_with('\n') {
            input.insert("\n", window, cx);
        }
    }
}

/// A file's chip in a text being written: its thumbnail or icon, and its name.
pub fn render_file_token(token: &InlineTokenContext, _: &mut Window, cx: &mut App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let path = PathBuf::from(token.token().id().strip_prefix("file:").unwrap_or_default());
    let mark = if is_image(&path) && path.is_file() {
        img(path.clone())
            .flex_none()
            .size(super::sizes::CHIP_THUMBNAIL)
            .rounded_sm()
            .object_fit(ObjectFit::Cover)
            .into_any_element()
    } else {
        icon(file_icon(&path), IconSize::Sm).flex_none().text_color(theme.muted_foreground).into_any_element()
    };
    h_flex()
        .gap_1()
        .px_1()
        .h(token.line_height())
        .max_w(token.available_width())
        .rounded_md()
        .border_1()
        .border_color(if token.is_selected() { theme.ring } else { theme.border })
        .bg(if token.is_selected() { theme.selection } else { theme.secondary })
        .text_color(theme.foreground)
        .child(mark)
        .child(div().min_w_0().truncate().child(token.token().label().clone()))
}

/// Opens the file a chip in a text being written stands for.
pub fn open_file_token(id: &str, window: &mut Window, cx: &mut App) {
    if let Some(path) = id.strip_prefix("file:") {
        lightbox::open_attachment(Path::new(path), &[], window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_paths_of_image_files_are_images() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, "x").unwrap();
            path.to_str().unwrap().to_owned()
        };
        let (one, two, notes) = (file("my grafik.png"), file("100%25.JPG"), file("notes.txt"));
        std::fs::create_dir(dir.path().join("folder.png")).unwrap();
        let folder = dir.path().join("folder.png").display().to_string();
        let gone = dir.path().join("gone.png").display().to_string();

        assert_eq!(pasted_images(&one), Some(vec![PathBuf::from(&one)]));
        // As they're named: nothing is decoded in a plain path.
        assert_eq!(pasted_images(&format!("{one}\r\n{two}\n")), Some(vec![PathBuf::from(&one), PathBuf::from(&two)]));
        for text in [
            notes.clone(),
            folder,
            gone,
            format!("{one}\n{notes}"),
            format!("see {one}"),
            format!("{one}\nlook at this"),
            format!("{one} {two}"),
            "my grafik.png".to_owned(),
            "https://example.com/a.png".to_owned(),
            "\n".to_owned(),
            String::new(),
        ] {
            assert_eq!(pasted_images(&text), None, "{text:?}");
        }
    }

    #[test]
    fn a_paste_is_files_text_or_what_could_not_be_read() {
        let image = |bytes: &[u8]| ClipboardItem::new_image(&gpui::Image::from_bytes(ImageFormat::Png, bytes.to_vec()));
        let quick = Duration::from_millis(5);
        let long = Duration::from_secs(4);

        let shot = image(b"png");
        assert_eq!(unread(Some(&shot), long), None, "slow, but it came");
        assert_eq!(
            pasted(&shot),
            Pasted::Files(vec![Clipped::Image(Image { media_type: "image/png", data: b"png".to_vec() })])
        );
        let text = ClipboardItem::new_string("https://example.com/a.png".into());
        assert_eq!(unread(Some(&text), quick), None);
        assert_eq!(pasted(&text), Pasted::Text);

        assert_eq!(unread(None, quick), None, "an empty clipboard");
        assert!(unread(None, long).is_some());
        assert!(unread(Some(&image(b"")), quick).is_some_and(|why| why.contains("image/png")));
    }

    fn section(title: &str, body: &str) -> Part {
        Part::Section { title: title.into(), body: body.into() }
    }

    #[test]
    fn a_closed_section_is_cut_out_of_the_text() {
        let text = "Intro\n+++ Agent notes\nsome **notes**\n\nmore\n+++\nAfter\n";
        assert_eq!(
            sections_of(text),
            [
                Part::Text("Intro\n".into()),
                section("Agent notes", "some **notes**\n\nmore\n"),
                Part::Text("After\n".into())
            ]
        );
    }

    #[test]
    fn an_unclosed_section_runs_to_the_end() {
        assert_eq!(sections_of("+++ Notes\nbody\nmore"), [section("Notes", "body\nmore")]);
    }

    #[test]
    fn markers_in_a_code_block_are_left_alone() {
        let text = "```\n+++ Not a section\n+++\n```\n";
        assert_eq!(sections_of(text), [Part::Text(text.into())]);
        let inside = "+++ Notes\n```\n+++\n```\nend\n+++\n";
        assert_eq!(sections_of(inside), [section("Notes", "```\n+++\n```\nend\n")]);
    }

    #[test]
    fn the_mcp_form_is_a_section_too() {
        assert_eq!(
            sections_of("a\n>>> Notes\nbody\n>>>\nb"),
            [Part::Text("a\n".into()), section("Notes", "body\n"), Part::Text("b".into())]
        );
        // A quote is not one, and a lone marker opens nothing.
        let quote = "> quoted\n+++\n>>>\n";
        assert_eq!(sections_of(quote), [Part::Text(quote.into())]);
    }

    #[test]
    fn a_text_shows_its_files_where_they_are() {
        let text = "Broken here:\n\n![a.png](<files/1/a.png>)\n\n[b.pdf](<files/2/b.pdf>)\nAfter, see [b.pdf](<files/2/b.pdf>).\n\
                    ```\n![c.png](<files/3/c.png>)\n```\n";
        let blocks = blocks_of(text);
        assert_eq!(blocks.len(), 3, "{blocks:?}");
        assert_eq!(blocks[0], Block::Text("Broken here:\n\n".into()));
        let Block::Files(row) = &blocks[1] else { panic!("{blocks:?}") };
        assert_eq!(
            row.iter().map(|embed| (embed.name.as_str(), embed.image)).collect::<Vec<_>>(),
            [("a.png", true), ("b.pdf", false)]
        );
        // A link inside a sentence, and one in a code block, stay text.
        let Block::Text(rest) = &blocks[2] else { panic!("{blocks:?}") };
        assert!(rest.starts_with("After, see [b.pdf]") && rest.contains("```\n![c.png]"), "{rest}");
    }

    #[test]
    fn an_image_inside_a_sentence_shows_there() {
        let text = "Before: ![a.png](<files/1/a.png>) after: ![b.png](<files/2/b.png>) ![c.png](files/3/c.png)\n\
                    and `![d.png](<files/4/d.png>)` in code.\n";
        let blocks = blocks_of(text);
        assert_eq!(blocks.len(), 5, "{blocks:?}");
        assert_eq!(blocks[4], Block::Text("and `![d.png](<files/4/d.png>)` in code.\n".into()));
        assert_eq!(blocks[0], Block::Text("Before: ".into()));
        assert!(matches!(&blocks[1], Block::Files(row) if row.len() == 1 && row[0].name == "a.png"), "{blocks:?}");
        assert_eq!(blocks[2], Block::Text(" after: ".into()));
        let Block::Files(row) = &blocks[3] else { panic!("{blocks:?}") };
        assert_eq!(row.iter().map(|embed| embed.name.as_str()).collect::<Vec<_>>(), ["b.png", "c.png"]);
        // What follows on the next line is text again; code shows as written.
        let blocks = blocks_of("![a.png](<files/1/a.png>) x\nNext `![d.png](<files/4/d.png>)`\n");
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        assert_eq!(blocks[1], Block::Text(" x\nNext `![d.png](<files/4/d.png>)`\n".into()));
    }

    #[test]
    fn an_image_or_video_linked_alone_on_its_line_shows_there() {
        let text = "[a.png](files/1/a.png) [b.mp4](files/2/b.mp4)\nSee [c.mp4](files/3/c.mp4).\n\
                    - [d.mp4](files/4/d.mp4)\nhttps://github.com/user-attachments/assets/1\n";
        let blocks = blocks_of(text);
        let Block::Files(row) = &blocks[0] else { panic!("{blocks:?}") };
        assert_eq!(row.iter().map(|embed| embed.name.as_str()).collect::<Vec<_>>(), ["a.png", "b.mp4"]);
        let Block::Text(rest) = &blocks[1] else { panic!("{blocks:?}") };
        assert!(rest.contains("See [c.mp4]") && rest.contains("- [d.mp4]"), "{rest}");
        assert!(matches!(&blocks[2], Block::Files(row) if row[0].name == "video"), "{blocks:?}");
    }

    #[test]
    fn images_fit_the_text() {
        assert_eq!(fit(Some((200., 100.))), (200., 100.));
        assert_eq!(fit(Some((1120., 400.))), (560., 200.));
        assert_eq!(fit(Some((400., 1680.))), (100., 420.));
        assert_eq!(fit(None), (IMAGE_WIDTH, IMAGE_HEIGHT / 2.));
    }

    #[test]
    fn a_draft_shows_its_files_as_chips() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileStore::new(dir.path());
        let staged = store.stage_bytes("new", "shot.png", b"png").unwrap();
        let text = format!("Look:\n{}\n", staged.embed());
        let content = editor_content(
            &text,
            &[store.draft_dir("new"), store.task_dir(ar_tasks::TaskId(1))],
            &HostedFiles::default(),
        );
        assert_eq!(content.tokens().len(), 1);
        let token = content.tokens()[0].token();
        assert_eq!(token.label().as_ref(), "shot.png");
        assert_eq!(token.id().as_ref(), format!("file:{}", staged.path.display()));
        assert_eq!(token.text().as_ref(), staged.embed());
    }
}
