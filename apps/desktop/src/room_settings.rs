//! The room's name and icon, edited together in a modal on Home.
use std::{
    cell::Cell,
    collections::HashMap,
    io::{Cursor, Read},
    path::Path,
    rc::Rc,
    sync::Arc,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Div, Entity, EventEmitter, FontWeight, MouseButton, PathPromptOptions,
    Pixels, Point, RenderImage, Subscription, Window, canvas, div, img, px, rgb,
};
use image::{DynamicImage, ImageDecoder as _, ImageReader};
use serde_json::json;

use crate::{
    Args, Shell,
    assets::Icon,
    auth,
    store::SavedRoom,
    text_input::{InputEvent, TextInput},
    theme::{ACCENT, DANGER, FIELD, LINE, TEXT_DIM, TEXT_FAINT, white},
    ui::{Kind, avatar, button, dimmed_button},
};

const CIRCLE: f32 = 184.0;
const VIEW: f32 = 216.0;
const MAX_FILE: u64 = 10 * 1024 * 1024;

pub struct Closed;
impl EventEmitter<Closed> for RoomSettings {}

struct Source {
    pixels: image::RgbaImage,
    image: Arc<RenderImage>,
}

/// One bounded decode off the UI thread; keep a preview of at most 1024 px.
fn read_image(path: &Path) -> anyhow::Result<Source> {
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    anyhow::ensure!(
        matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp"),
        "Choose a PNG, JPG or WebP image."
    );
    let file = std::fs::File::open(path)?;
    anyhow::ensure!(
        file.metadata()?.len() <= MAX_FILE,
        "Choose an image smaller than 10 MB."
    );
    let bytes = read_bounded(file)?;
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    anyhow::ensure!(
        matches!(
            reader.format(),
            Some(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
        ),
        "Choose a PNG, JPG or WebP image."
    );
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= 24_000_000,
        "Choose an image no larger than 24 megapixels."
    );
    limits.reserve(decoder.total_bytes())?;
    decoder.set_limits(limits)?;
    let orientation = decoder.orientation()?;
    let preview = oriented_preview(DynamicImage::from_decoder(decoder)?, orientation);
    let pixels = preview.into_rgba8();
    let image = render_image(pixels.clone());
    Ok(Source { pixels, image })
}

fn read_bounded(input: impl Read) -> anyhow::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "Choose an image smaller than 10 MB."
    );
    Ok(bytes)
}
fn oriented_preview(
    mut decoded: DynamicImage,
    orientation: image::metadata::Orientation,
) -> DynamicImage {
    if decoded.width() > 1024 || decoded.height() > 1024 {
        decoded = decoded.thumbnail(1024, 1024);
    }
    // Quarter-turn rotations allocate a second image; rotate only the thumbnail.
    decoded.apply_orientation(orientation);
    decoded
}

fn render_image(mut pixels: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(pixels)]))
}
fn icon_image(icon: &str) -> Option<Arc<RenderImage>> {
    if icon.len() > 90_000 {
        return None;
    }
    let bytes = STANDARD
        .decode(icon.strip_prefix("data:image/png;base64,")?)
        .ok()?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(128);
    limits.max_image_height = Some(128);
    limits.max_alloc = Some(1024 * 1024);
    reader.limits(limits);
    Some(render_image(reader.decode().ok()?.into_rgba8()))
}
fn face(image: Option<Arc<RenderImage>>, name: &str, size: f32) -> Div {
    match image {
        Some(image) => div()
            .size(px(size))
            .flex_none()
            .child(img(image).size_full().rounded_full()),
        None => avatar(name, size),
    }
}

struct CachedIcon {
    data: String,
    image: Arc<RenderImage>,
}
/// Home owns only the current icon for each room. Modal images are independent.
#[derive(Default)]
pub(crate) struct RoomIcons {
    icons: HashMap<String, CachedIcon>,
}
impl RoomIcons {
    pub fn sync(&mut self, rooms: &[SavedRoom]) -> Vec<Arc<RenderImage>> {
        let mut removed = Vec::new();
        self.icons.retain(|id, entry| {
            let keep = rooms
                .iter()
                .any(|r| r.id == *id && r.icon.as_ref() == Some(&entry.data));
            if !keep {
                removed.push(entry.image.clone());
            }
            keep
        });
        for room in rooms {
            if !self.icons.contains_key(&room.id)
                && let Some(data) = &room.icon
                && let Some(image) = icon_image(data)
            {
                self.icons.insert(
                    room.id.clone(),
                    CachedIcon {
                        data: data.clone(),
                        image,
                    },
                );
            }
        }
        removed
    }
    pub fn get(&self, id: &str) -> Option<Arc<RenderImage>> {
        self.icons.get(id).map(|i| i.image.clone())
    }
    pub fn clear(&mut self) -> Vec<Arc<RenderImage>> {
        self.icons.drain().map(|(_, i)| i.image).collect()
    }
}
pub(crate) fn release_icons(images: Vec<Arc<RenderImage>>, cx: &mut App) {
    if !images.is_empty() {
        cx.defer(move |cx| {
            for image in images {
                cx.drop_image(image, None);
            }
        });
    }
}

#[derive(Clone, Copy)]
struct Drag {
    start: Point<Pixels>,
    x: f32,
    y: f32,
}

pub struct RoomSettings {
    room: SavedRoom,
    args: Args,
    owner: bool,
    input: Entity<TextInput>,
    icon: Option<String>,
    icon_image: Option<Arc<RenderImage>>,
    icon_changed: bool,
    source: Option<Source>,
    zoom: f32,
    x: f32,
    y: f32,
    drag: Option<Drag>,
    slider_drag: bool,
    slider: Rc<Cell<Bounds<Pixels>>>,
    busy: bool,
    closing: bool,
    confirm_close: bool,
    loading: bool,
    error: String,
    _input: Subscription,
    _release: Subscription,
}
impl RoomSettings {
    pub fn new(room: SavedRoom, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let shell = Shell::global(cx);
        let s = shell.read(cx);
        let owner = s.principal.as_ref().is_some_and(|p| p.id == room.owner);
        let args = s.args.clone();
        let input = cx.new(|cx| TextInput::new(room.name.clone(), "Room name", cx));
        input.update(cx, |i, cx| i.focus(window, cx));
        let subscription = cx.subscribe_in(&input, window, |this, _, event, _, cx| match event {
            InputEvent::Cancel if !this.busy => cx.emit(Closed),
            InputEvent::Submit => this.save(cx),
            _ => {
                this.confirm_close = false;
                cx.notify();
            }
        });
        Self {
            icon: room.icon.clone(),
            icon_image: room.icon.as_deref().and_then(icon_image),
            icon_changed: false,
            room,
            args,
            owner,
            input,
            source: None,
            zoom: 1.0,
            x: 0.0,
            y: 0.0,
            drag: None,
            slider_drag: false,
            slider: Rc::new(Cell::new(Bounds::default())),
            busy: false,
            closing: false,
            confirm_close: false,
            loading: false,
            error: String::new(),
            _input: subscription,
            _release: cx.on_release(|this, cx| {
                let mut images: Vec<_> = this.icon_image.take().into_iter().collect();
                if let Some(source) = this.source.take() {
                    images.push(source.image);
                }
                release_icons(images, cx);
            }),
        }
    }
    #[cfg(feature = "snapshot")]
    pub(crate) fn scripted(&mut self, action: &str, cx: &mut Context<Self>) {
        if let Some(path) = action.strip_prefix("room-icon=") {
            match read_image(Path::new(path)) {
                Ok(source) => {
                    self.replace_source(Some(source), cx);
                    self.icon_changed = true;
                    self.zoom = 1.0;
                    self.x = 0.0;
                    self.y = 0.0;
                }
                Err(e) => self.error = e.to_string(),
            }
        } else if let Some(zoom) = action
            .strip_prefix("room-icon-zoom=")
            .and_then(|v| v.parse().ok())
        {
            self.set_zoom(zoom, cx);
        } else if let Some(name) = action.strip_prefix("room-settings-name=") {
            self.input
                .update(cx, |i, cx| i.set_text(name.replace('_', " "), cx));
        } else if action == "room-settings-save" {
            self.save(cx);
        } else if action == "room-settings-close" {
            self.close_room(cx);
        } else if action == "room-settings-cancel" {
            cx.emit(Closed);
        }
        cx.notify();
    }

    fn close_room(&mut self, cx: &mut Context<Self>) {
        if !self.owner || self.busy || self.loading || !self.current_session(cx) {
            return;
        }
        let args = self.args.clone();
        let id = self.room.id.clone();
        self.busy = true;
        self.closing = true;
        self.confirm_close = false;
        self.error.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = close_remote_room(&args, &id).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.closing = false;
                if !this.current_session(cx) {
                    cx.emit(Closed);
                    return;
                }
                match result {
                    Ok(()) => {
                        Shell::global(cx).update(cx, |s, cx| {
                            s.store.close_room(&id);
                            s.store.save();
                            cx.notify();
                        });
                        let room_id = id.clone();
                        crate::home::with_home(cx, move |home, _, cx| {
                            home.forget_room(&room_id, cx);
                        });
                        cx.emit(Closed);
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        if recovered {
                            cx.emit(Closed);
                        } else {
                            this.error = e.to_string();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn replace_source(&mut self, source: Option<Source>, cx: &mut Context<Self>) {
        if let Some(previous) = std::mem::replace(&mut self.source, source) {
            // Run after any current window update, so its atlas is available too.
            cx.defer(move |cx| cx.drop_image(previous.image, None));
        }
    }
    fn current_session(&self, cx: &App) -> bool {
        Shell::global(cx).read(cx).args.session == self.args.session
    }
    fn choose(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.loading {
            return;
        }
        self.confirm_close = false;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose image".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            if this
                .update(cx, |this, cx| {
                    this.loading = true;
                    this.error.clear();
                    cx.notify();
                })
                .is_err()
            {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move { read_image(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(source) => {
                        this.replace_source(Some(source), cx);
                        this.icon_changed = true;
                        this.zoom = 1.0;
                        this.x = 0.0;
                        this.y = 0.0;
                    }
                    Err(e) => this.error = format!("Could not open image. {e}"),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn layout(&self) -> (f32, f32, f32) {
        let Some(source) = &self.source else {
            return (0.0, 0.0, 1.0);
        };
        let (w, h) = source.pixels.dimensions();
        let scale = CIRCLE / w.min(h) as f32 * self.zoom;
        (w as f32 * scale, h as f32 * scale, scale)
    }
    fn clamp(&mut self) {
        let (w, h, _) = self.layout();
        self.x = self
            .x
            .clamp(-(w - CIRCLE).max(0.0) / 2.0, (w - CIRCLE).max(0.0) / 2.0);
        self.y = self
            .y
            .clamp(-(h - CIRCLE).max(0.0) / 2.0, (h - CIRCLE).max(0.0) / 2.0);
    }
    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom.clamp(1.0, 3.0);
        self.clamp();
        cx.notify();
    }
    fn slider_at(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let bounds = self.slider.get();
        let fraction =
            f32::from(position.x - bounds.origin.x) / f32::from(bounds.size.width).max(1.0);
        self.set_zoom(1.0 + fraction * 2.0, cx);
    }
    fn cropped(&self) -> anyhow::Result<Option<String>> {
        let Some(source) = &self.source else {
            return Ok(self.icon.clone());
        };
        let crop = crop_image(&source.pixels, self.zoom, self.x, self.y);
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::ImageRgba8(crop).write_to(&mut bytes, image::ImageFormat::Png)?;
        Ok(Some(format!(
            "data:image/png;base64,{}",
            STANDARD.encode(bytes.into_inner())
        )))
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.loading || !self.current_session(cx) {
            return;
        }
        let name: String = self.input.read(cx).text().trim().chars().take(64).collect();
        if name.is_empty() {
            return;
        }
        if !self.owner {
            Shell::global(cx).update(cx, |s, cx| s.rename_room(&self.room.id, &name, cx));
            cx.emit(Closed);
            return;
        }
        let icon = if self.icon_changed {
            match self.cropped() {
                Ok(icon) => Some(icon),
                Err(e) => {
                    self.error = e.to_string();
                    cx.notify();
                    return;
                }
            }
        } else {
            None
        };
        self.busy = true;
        self.input
            .update(cx, |input, cx| input.set_read_only(true, cx));
        self.error.clear();
        cx.notify();
        let args = self.args.clone();
        let id = self.room.id.clone();
        cx.spawn(async move |this, cx| {
            let result = update_settings(&args, &id, &name, icon).await;
            let _ = this.update(cx, |this, cx| {
                if !this.current_session(cx) {
                    cx.emit(Closed);
                    return;
                }
                this.busy = false;
                this.input
                    .update(cx, |input, cx| input.set_read_only(false, cx));
                match result {
                    Ok(reply) => {
                        Shell::global(cx).update(cx, |s, cx| {
                            s.store.rename_room(&id, &reply.room.name);
                            s.store.cache_room(reply.room);
                            s.store.save();
                            cx.notify();
                        });
                        if let Some(warning) = reply.warning {
                            this.error = warning;
                        } else {
                            cx.emit(Closed);
                        }
                    }
                    Err(e) => {
                        let recovered = Shell::global(cx)
                            .update(cx, |s, cx| s.recover_auth(&e, args.session.as_deref(), cx));
                        if recovered {
                            cx.emit(Closed);
                        } else {
                            this.error = e.to_string();
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn crop_view(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let source = self.source.as_ref().unwrap();
        let (w, h, _) = self.layout();
        let image = source.image.clone();
        let left = VIEW / 2.0 - w / 2.0 + self.x;
        let top = VIEW / 2.0 - h / 2.0 + self.y;
        div()
            .id("icon-crop")
            .relative()
            .size(px(VIEW))
            .rounded(px(10.0))
            .overflow_hidden()
            .bg(rgb(FIELD))
            .cursor_move()
            .child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(w))
                    .h(px(h))
                    .child(img(image).size_full()),
            )
            // Rounded divs only clip child images to a rectangle in GPUI. Paint
            // a real circular hole instead, over one unmodified preview image.
            .child(
                canvas(
                    |_, _, _| {},
                    |bounds, _, window, _| {
                        let mut mask = gpui::PathBuilder::fill().with_style(gpui::PathStyle::Fill(
                            gpui::FillOptions::default().with_fill_rule(gpui::FillRule::EvenOdd),
                        ));
                        mask.move_to(bounds.origin);
                        mask.line_to(bounds.origin + gpui::point(bounds.size.width, px(0.0)));
                        mask.line_to(
                            bounds.origin + gpui::point(bounds.size.width, bounds.size.height),
                        );
                        mask.line_to(bounds.origin + gpui::point(px(0.0), bounds.size.height));
                        mask.close();
                        for i in 0..96 {
                            let angle = i as f32 * std::f32::consts::TAU / 96.0;
                            let p = bounds.origin
                                + gpui::point(
                                    px(VIEW / 2.0 + angle.cos() * CIRCLE / 2.0),
                                    px(VIEW / 2.0 + angle.sin() * CIRCLE / 2.0),
                                );
                            if i == 0 {
                                mask.move_to(p);
                            } else {
                                mask.line_to(p);
                            }
                        }
                        mask.close();
                        if let Ok(path) = mask.build() {
                            window.paint_path(path, gpui::black().opacity(0.5));
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(px(16.0))
                    .top(px(16.0))
                    .size(px(CIRCLE))
                    .rounded_full()
                    .border_1()
                    .border_color(white(0.7)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    if !this.busy {
                        this.drag = Some(Drag {
                            start: e.position,
                            x: this.x,
                            y: this.y,
                        });
                        cx.stop_propagation();
                    }
                }),
            )
            .on_scroll(cx.listener(|this, e: &gpui::ScrollEvent, _, cx| {
                if !this.busy {
                    this.set_zoom(
                        this.zoom + f32::from(e.delta.pixel_delta(px(16.0)).y) * 0.005,
                        cx,
                    );
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }
}
impl Render for RoomSettings {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = !self.busy && !self.loading;
        let name = self.input.read(cx).text().to_owned();
        let can_save = enabled && !name.trim().is_empty();
        let view = cx.entity();
        let tracker = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moving = view.clone();
                window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    moving.update(cx, |this, cx| {
                        if e.pressed_button != Some(MouseButton::Left) {
                            this.drag = None;
                            this.slider_drag = false;
                            return;
                        }
                        if this.busy {
                            return;
                        }
                        if this.slider_drag {
                            this.slider_at(e.position, cx);
                        } else if let Some(drag) = this.drag {
                            this.x = drag.x + f32::from(e.position.x - drag.start.x);
                            this.y = drag.y + f32::from(e.position.y - drag.start.y);
                            this.clamp();
                            cx.notify();
                        }
                    });
                });
                window.on_mouse_event(move |_: &gpui::MouseUpEvent, phase, _, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        view.update(cx, |this, _| {
                            this.drag = None;
                            this.slider_drag = false;
                        });
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let slider_bounds = self.slider.clone();
        let slider = div()
            .id("icon-zoom")
            .relative()
            .flex_1()
            .h(px(24.0))
            .cursor_pointer()
            .child(
                canvas(
                    move |bounds, _, _| slider_bounds.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(10.0))
                    .w_full()
                    .h(px(4.0))
                    .rounded_full()
                    .bg(rgb(LINE)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(5.0))
                    .left(gpui::relative((self.zoom - 1.0) / 2.0))
                    .ml(px(-7.0))
                    .size(px(14.0))
                    .rounded_full()
                    .bg(rgb(ACCENT)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &gpui::MouseDownEvent, _, cx| {
                    if !this.busy {
                        this.slider_drag = true;
                        this.slider_at(e.position, cx);
                        cx.stop_propagation();
                    }
                }),
            );
        div().w_full().relative().flex().flex_col().gap(px(12.0))
            .child(div().text_size(px(19.0)).font_weight(FontWeight::BOLD).child("Room settings"))
            .child(div().flex().flex_col().gap(px(7.0)).child(label("Room name"))
                .child(div().id("room-name-field").h(px(42.0)).px(px(12.0)).flex().items_center().rounded(px(10.0)).bg(rgb(FIELD)).border_1().border_color(rgb(LINE)).text_size(px(15.0)).child(self.input.clone()).when(self.busy, |el| el.opacity(0.6))
                    .on_mouse_down(MouseButton::Left,cx.listener(|this,_,window,cx| this.input.update(cx,|i,cx| i.focus(window,cx))))))
            .when(self.owner, |el| el.when(self.source.is_none(), |el| el.child(label("Room icon")))
                .child(div().flex().flex_col().items_center().gap(px(8.0))
                    .child(if self.source.is_some() { self.crop_view(cx) } else { face(self.icon_image.clone(), &name, 88.0).into_any_element() })
                    .when(self.source.is_some(), |el| el.child(hint("Drag to position"))
                        .child(div().w_full().flex().items_center().gap(px(12.0)).child(label("Zoom")).child(slider).child(label(&format!("{}%",(self.zoom*100.0).round() as u32)))))
                    .child(div().flex().items_center().gap(px(14.0))
                        .child(action_button("choose-icon", if self.loading { "Opening…" } else if self.source.is_some() || self.icon.is_some() { "Change image" } else { "Choose image" },Kind::Secondary,enabled)
                            .on_click(cx.listener(|this,_,_,cx| this.choose(cx))))
                        .when(self.source.is_some() || self.icon.is_some(), |el| el.child(action_button("remove-icon","Remove",Kind::Secondary,enabled)
                            .on_click(cx.listener(|this,_,_,cx| { if !this.busy && !this.loading { this.confirm_close=false; this.replace_source(None,cx); release_icons(this.icon_image.take().into_iter().collect(),cx); this.icon=None; this.icon_changed=true; this.error.clear(); cx.notify(); } })))))
                    .when(self.source.is_none(), |el| el.child(hint("PNG, JPG or WebP · up to 10 MB")))))
            .when(!self.owner, |el| el.child(hint("This name is only for you on this computer.\nOnly the owner can change the room’s icon.")))
            .when(self.owner, |el| {
                let confirming = self.confirm_close;
                el.child(
                    div()
                        .mt(px(4.0))
                        .pt(px(12.0))
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(6.0))
                        .child(
                            button(
                                "close-room",
                                if self.closing {
                                    "Closing…"
                                } else if confirming {
                                    "Confirm: close for everyone"
                                } else {
                                    "Close room"
                                },
                                Some(Icon::Trash),
                                if confirming {
                                    Kind::Danger
                                } else {
                                    Kind::Secondary
                                },
                                true,
                            )
                            .when(!enabled, |b| b.opacity(0.45))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.busy && !this.loading {
                                    if confirming {
                                        this.close_room(cx);
                                    } else {
                                        this.confirm_close = true;
                                        cx.notify();
                                    }
                                }
                            })),
                        )
                        .child(hint(
                            "Closes the room and disconnects everyone. Local history stays on this computer.",
                        )),
                )
            })
            .when(!self.error.is_empty(), |el| el.child(div().text_size(px(12.0)).text_color(rgb(DANGER)).child(self.error.clone())))
            .child(div().mt_auto().pt(px(16.0)).border_t_1().border_color(rgb(LINE)).flex().justify_end().gap(px(8.0))
                .child(action_button("cancel-room-settings","Cancel",Kind::Secondary,!self.busy).on_click(cx.listener(|this,_,_,cx| { if !this.busy { cx.emit(Closed); } })))
                .child(action_button("save-room-settings",if self.busy && !self.closing { "Saving…" } else { "Save changes" },Kind::Primary,can_save).on_click(cx.listener(|this,_,_,cx| this.save(cx)))))
            .child(tracker)
    }
}
fn action_button(id: &'static str, text: &str, kind: Kind, enabled: bool) -> gpui::Stateful<Div> {
    if enabled {
        button(id, text.to_owned(), None, kind, false)
    } else {
        dimmed_button(id, text.to_owned(), None, kind, false)
    }
}

struct SettingsReply {
    room: SavedRoom,
    warning: Option<String>,
}

async fn close_remote_room(args: &Args, id: &str) -> anyhow::Result<()> {
    auth::request(
        &args.server,
        args.session.as_deref(),
        &format!("/rooms/{id}"),
        Some(json!({})),
        "DELETE",
    )
    .await?;
    Ok(())
}

async fn update_settings(
    args: &Args,
    id: &str,
    name: &str,
    icon: Option<Option<String>>,
) -> anyhow::Result<SettingsReply> {
    let mut body = json!({"name":name});
    if let Some(icon) = &icon {
        body["icon"] = json!(icon);
    }
    let response = auth::request(
        &args.server,
        args.session.as_deref(),
        &format!("/rooms/{id}"),
        Some(body),
        "PATCH",
    )
    .await?;
    if response["ok"] == true {
        let detail = auth::request(
            &args.server,
            args.session.as_deref(),
            &format!("/rooms/{id}"),
            None,
            "GET",
        )
        .await?;
        let warning = (icon.as_ref().is_some_and(Option::is_some)
            && detail["room"].get("icon").is_none())
        .then(|| {
            "The room name was saved. Update your Cubie server to change room icons.".to_owned()
        });
        return Ok(SettingsReply {
            room: serde_json::from_value(detail["room"].clone())?,
            warning,
        });
    }
    Ok(SettingsReply {
        room: serde_json::from_value(response)?,
        warning: None,
    })
}

/// Sample the exact floating-point source rectangle shown by the GPU preview.
fn crop_image(pixels: &image::RgbaImage, zoom: f32, x: f32, y: f32) -> image::RgbaImage {
    let (w, h) = pixels.dimensions();
    let side = w.min(h) as f32 / zoom;
    let scale = CIRCLE / side;
    let left = (w as f32 - side) / 2.0 - x / scale;
    let top = (h as f32 - side) / 2.0 - y / scale;
    let step = side / 128.0;
    image::RgbaImage::from_fn(128, 128, |ox, oy| {
        if step > 1.0 {
            // Every covered source pixel contributes when reducing an image.
            // Sampling only at the center aliases away fine repeating details.
            sample_area(
                pixels,
                left + ox as f32 * step,
                top + oy as f32 * step,
                left + (ox + 1) as f32 * step,
                top + (oy + 1) as f32 * step,
            )
        } else {
            let u = (left + (ox as f32 + 0.5) * step) / w as f32;
            let v = (top + (oy as f32 + 0.5) * step) / h as f32;
            image::imageops::sample_bilinear(pixels, u.clamp(0.0, 1.0), v.clamp(0.0, 1.0)).unwrap()
        }
    })
}

/// Average a fractional source rectangle, including partial pixels at its edges.
fn sample_area(
    pixels: &image::RgbaImage,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
) -> image::Rgba<u8> {
    let left = left.clamp(0.0, pixels.width() as f32);
    let right = right.clamp(left, pixels.width() as f32);
    let top = top.clamp(0.0, pixels.height() as f32);
    let bottom = bottom.clamp(top, pixels.height() as f32);
    let mut sum = [0.0; 4];
    let mut area = 0.0;
    for y in top.floor() as u32..bottom.ceil() as u32 {
        let dy = bottom.min((y + 1) as f32) - top.max(y as f32);
        for x in left.floor() as u32..right.ceil() as u32 {
            let weight = dy * (right.min((x + 1) as f32) - left.max(x as f32));
            let pixel = pixels.get_pixel(x, y).0;
            let coverage = weight * f32::from(pixel[3]) / 255.0;
            for (sum, channel) in sum[..3].iter_mut().zip(pixel[..3].iter()) {
                *sum += f32::from(*channel) * coverage;
            }
            sum[3] += f32::from(pixel[3]) * weight;
            area += weight;
        }
    }
    let coverage = sum[3] / 255.0;
    let color = |value: f32, divisor: f32| {
        (value / divisor.max(f32::EPSILON))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    image::Rgba([
        color(sum[0], coverage),
        color(sum[1], coverage),
        color(sum[2], coverage),
        color(sum[3], area),
    ])
}

fn label(text: &str) -> Div {
    div()
        .text_size(px(13.0))
        .text_color(rgb(TEXT_DIM))
        .child(text.to_owned())
}
fn hint(text: &str) -> Div {
    div()
        .text_size(px(12.0))
        .text_color(rgb(TEXT_FAINT))
        .child(text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_all_three_formats_and_bounds_the_retained_preview() {
        let pixels = image::RgbImage::from_pixel(1200, 600, image::Rgb([30, 120, 180]));
        let dir = std::env::temp_dir().join(format!("cubie-room-icon-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (extension, format) in [
            ("png", image::ImageFormat::Png),
            ("jpg", image::ImageFormat::Jpeg),
            ("webp", image::ImageFormat::WebP),
        ] {
            let path = dir.join(format!("sample.{extension}"));
            // WebP's lossless encoder takes RGBA; JPEG takes RGB.
            let image = DynamicImage::ImageRgb8(pixels.clone());
            let image = if extension == "webp" {
                DynamicImage::ImageRgba8(image.into_rgba8())
            } else {
                image
            };
            image.save_with_format(&path, format).unwrap();
            let source = read_image(&path).unwrap();
            assert_eq!(source.pixels.dimensions(), (1024, 512));
            assert_eq!(source.pixels.get_pixel(500, 250).0[3], 255);
        }
        let invalid = dir.join("bad.png");
        std::fs::write(&invalid, b"not an image").unwrap();
        assert!(read_image(&invalid).is_err());
        let unsupported = dir.join("sample.gif");
        assert!(
            read_image(&unsupported)
                .err()
                .unwrap()
                .to_string()
                .contains("PNG, JPG or WebP")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_requests_preserve_untouched_icons_and_use_the_servers_room() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let responder = std::thread::spawn(move || {
            for expected in [
                json!({"name":"New name"}),
                json!({"name":"New name","icon":null}),
                json!({"name":"New name","icon":"chosen"}),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                }
                let headers = String::from_utf8(headers).unwrap();
                assert!(headers.starts_with("PATCH /api/rooms/room "));
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|v| v.parse().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                    expected
                );
                let body=json!({"id":"room","name":"Server name","kind":"private","owner":"owner","icon":"persisted"}).to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let args = Args {
            server,
            web: "http://localhost".into(),
            session: Some("fixture".into()),
            name: "Owner".into(),
            name_given: true,
            room: None,
            camera: false,
            regular: false,
        };
        for icon in [None, Some(None), Some(Some("chosen".into()))] {
            let saved =
                crate::test_support::block_on(update_settings(&args, "room", "New name", icon))
                    .unwrap();
            assert_eq!(saved.room.name, "Server name");
            assert_eq!(saved.room.icon.as_deref(), Some("persisted"));
        }
        responder.join().unwrap();
    }

    #[test]
    fn tiny_zoomed_crop_blends_the_pixels_crossed_by_the_preview() {
        let source = image::RgbaImage::from_fn(2, 2, |x, y| match (x, y) {
            (0, 0) => image::Rgba([255, 0, 0, 255]),
            (1, 0) => image::Rgba([0, 255, 0, 255]),
            (0, 1) => image::Rgba([0, 0, 255, 255]),
            _ => image::Rgba([255, 255, 255, 255]),
        });
        let crop = crop_image(&source, 3.0, 0.0, 0.0);
        assert_eq!(crop.dimensions(), (128, 128));
        let top_left = crop.get_pixel(0, 0);
        let bottom_right = crop.get_pixel(127, 127);
        assert_ne!(top_left, bottom_right);
        assert!(top_left.0[..3].iter().all(|c| *c > 0));
        assert!(bottom_right.0[..3].iter().all(|c| *c > 0));
        let center = crop.get_pixel(64, 64);
        assert!(center.0[..3].iter().all(|c| (125..=130).contains(c)));
        let one = image::RgbaImage::from_pixel(1, 1, image::Rgba([17, 80, 140, 120]));
        assert!(
            crop_image(&one, 3.0, 0.0, 0.0)
                .pixels()
                .all(|p| p.0 == [17, 80, 140, 120])
        );
    }
    #[test]
    fn small_sources_stay_small_and_sixteen_bit_output_is_budgeted() {
        let dir = std::env::temp_dir().join(format!("cubie-icon-limits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tiny = dir.join("tiny.png");
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
            .save(&tiny)
            .unwrap();
        assert_eq!(read_image(&tiny).unwrap().pixels.dimensions(), (1, 1));
        // A 4000×6000 RGBA16 header requires 192 MB, rejected before pixel data is read.
        let large = dir.join("large.png");
        std::fs::write(&large, STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAD6AAABdwEAYAAAD44PHHAAAACElEQVR4nAMAAAAAAUgGidIAAAAASUVORK5CYII=").unwrap()).unwrap();
        let error = read_image(&large).err().unwrap();
        let image::ImageError::Limits(limit) = error.downcast_ref::<image::ImageError>().unwrap()
        else {
            panic!("expected a pre-allocation limit: {error}");
        };
        assert!(matches!(
            limit.kind(),
            image::error::LimitErrorKind::InsufficientMemory
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saved_icon_cache_keeps_only_current_rooms_and_versions() {
        let encode = |red| {
            let pixels = image::RgbaImage::from_pixel(128, 128, image::Rgba([red, 30, 40, 255]));
            let mut png = Cursor::new(Vec::new());
            pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
            format!(
                "data:image/png;base64,{}",
                STANDARD.encode(png.into_inner())
            )
        };
        let mut room = SavedRoom {
            id: "room".into(),
            icon: Some(encode(10)),
            ..Default::default()
        };
        let mut cache = RoomIcons::default();
        assert!(cache.sync(&[room.clone()]).is_empty());
        let first = cache.get("room").unwrap();
        let first_weak = Arc::downgrade(&first);
        assert!(cache.sync(&[room.clone()]).is_empty());
        assert!(Arc::ptr_eq(&first, &cache.get("room").unwrap()));
        drop(first);
        room.icon = Some(encode(20));
        let removed = cache.sync(&[room]);
        assert_eq!(removed.len(), 1);
        assert!(first_weak.upgrade().is_some());
        drop(removed);
        assert!(first_weak.upgrade().is_none());
        let latest_weak = Arc::downgrade(&cache.get("room").unwrap());
        drop(cache.sync(&[]));
        assert!(cache.icons.is_empty());
        assert!(latest_weak.upgrade().is_none());
    }

    #[test]
    fn legacy_success_responses_keep_renaming_working_and_explain_unsupported_icons() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let responder = std::thread::spawn(move || {
            for i in 0..4 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut headers = Vec::new();
                while !headers.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    headers.push(byte[0]);
                }
                let headers = String::from_utf8(headers).unwrap();
                let method = if i % 2 == 0 { "PATCH" } else { "GET" };
                assert!(headers.starts_with(&format!("{method} /api/rooms/room ")));
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length: ")
                            .map(|v| v.parse().unwrap())
                    })
                    .unwrap_or(0);
                let mut input = vec![0; length];
                stream.read_exact(&mut input).unwrap();
                let body=if i%2==0 { json!({"ok":true}) } else { json!({"room":{"id":"room","name":"Server name","kind":"private","owner":"owner"}}) }.to_string();
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let args = Args {
            server,
            web: "http://localhost".into(),
            session: Some("fixture".into()),
            name: "Owner".into(),
            name_given: true,
            room: None,
            camera: false,
            regular: false,
        };
        let saved =
            crate::test_support::block_on(update_settings(&args, "room", "Rename", None)).unwrap();
        assert_eq!(saved.room.name, "Server name");
        let partial = crate::test_support::block_on(update_settings(
            &args,
            "room",
            "Rename",
            Some(Some("chosen".into())),
        ))
        .unwrap();
        assert_eq!(partial.room.name, "Server name");
        assert!(
            partial
                .warning
                .unwrap()
                .contains("name was saved. Update your Cubie server")
        );
        responder.join().unwrap();
    }
    #[test]
    fn an_unbounded_input_is_stopped_at_the_compressed_file_limit() {
        struct Growing {
            read: usize,
        }
        impl Read for Growing {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                buffer.fill(0);
                self.read += buffer.len();
                Ok(buffer.len())
            }
        }
        let mut input = Growing { read: 0 };
        assert!(
            read_bounded(&mut input)
                .unwrap_err()
                .to_string()
                .contains("10 MB")
        );
        assert_eq!(input.read as u64, MAX_FILE + 1);
    }

    #[test]
    fn quarter_turns_keep_the_preview_bounded_and_upright() {
        use image::GenericImageView as _;
        let source = image::RgbImage::from_fn(1600, 800, |x, _| {
            if x < 800 {
                image::Rgb([255, 0, 0])
            } else {
                image::Rgb([0, 0, 255])
            }
        });
        let preview = oriented_preview(
            DynamicImage::ImageRgb8(source),
            image::metadata::Orientation::Rotate90,
        );
        assert_eq!(preview.dimensions(), (512, 1024));
        assert_eq!(preview.get_pixel(256, 0).0, [255, 0, 0, 255]);
        assert_eq!(preview.get_pixel(256, 1023).0, [0, 0, 255, 255]);
    }
    #[test]
    fn shrinking_a_crop_preserves_detail_across_its_entire_source_area() {
        for (checker, expected) in [(false, 64), (true, 16)] {
            let source = image::RgbaImage::from_fn(1024, 1024, |x, y| {
                let white = x % 8 < 2 && (!checker || y % 8 < 2);
                let value = if white { 255 } else { 0 };
                image::Rgba([value, value, value, 255])
            });
            let crop = crop_image(&source, 1.0, 0.0, 0.0);
            assert!(
                crop.pixels()
                    .all(|p| p.0 == [expected, expected, expected, 255])
            );
        }
        // A non-integer pan keeps the exact fractional crop instead of rounding it.
        let source = image::RgbaImage::from_fn(1024, 512, |x, _| {
            let value = if x % 4 == 0 { 255 } else { 0 };
            image::Rgba([value, value, value, 255])
        });
        let crop = crop_image(&source, 1.0, -0.25 * CIRCLE / 512.0, 0.0);
        assert!(crop.pixels().all(|p| p.0 == [64, 64, 64, 255]));
    }
    #[test]
    fn shrinking_transparent_icons_does_not_mix_in_invisible_colors() {
        let source = image::RgbaImage::from_fn(256, 256, |x, _| {
            if x % 2 == 0 {
                image::Rgba([255, 0, 0, 0])
            } else {
                image::Rgba([0, 0, 255, 255])
            }
        });
        let crop = crop_image(&source, 1.0, 0.0, 0.0);
        assert!(crop.pixels().all(|p| p.0 == [0, 0, 255, 128]));
    }
    #[test]
    fn close_room_preserves_401_for_session_recovery() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            thread,
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let task = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let headers = String::from_utf8(request).unwrap();
            assert!(headers.starts_with("DELETE /api/rooms/r HTTP/1.1\r\n"));
            let length = headers
                .lines()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length: ")
                        .map(|s| s.parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            let mut body_bytes = vec![0; length];
            stream.read_exact(&mut body_bytes).unwrap();
            let body = r#"{"error":"expired"}"#;
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let args = Args {
            session: Some("test-session".into()),
            server,
            web: "http://localhost".into(),
            name: "Owner".into(),
            name_given: true,
            room: None,
            camera: false,
            regular: false,
        };
        let err = crate::test_support::block_on(close_remote_room(&args, "r")).unwrap_err();
        assert!(auth::unauthorized(&err));
        task.join().unwrap();
    }
}
