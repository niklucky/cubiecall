//! The room's name and icon, edited together in a modal on Home.
use std::{cell::Cell, io::Cursor, path::Path, rc::Rc, sync::Arc};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::prelude::*;
use gpui::{
    App, Bounds, Context, Div, Entity, EventEmitter, FontWeight, Image, ImageFormat, MouseButton,
    PathPromptOptions, Pixels, Point, Subscription, Window, canvas, div, img, px, rgb,
};
use image::{DynamicImage, ImageDecoder as _, ImageReader};
use serde_json::json;

use crate::{
    Args, Shell, auth,
    store::SavedRoom,
    text_input::{InputEvent, TextInput},
    theme::{ACCENT, DANGER, FIELD, LINE, TEXT_DIM, TEXT_FAINT, white},
    ui::{Kind, avatar, button},
};

const CIRCLE: f32 = 184.0;
const VIEW: f32 = 216.0;
const MAX_FILE: u64 = 10 * 1024 * 1024;

pub struct Closed;
impl EventEmitter<Closed> for RoomSettings {}

struct Source {
    pixels: image::RgbaImage,
    image: Arc<Image>,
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
    anyhow::ensure!(
        std::fs::metadata(path)?.len() <= MAX_FILE,
        "Choose an image smaller than 10 MB."
    );
    let bytes = std::fs::read(path)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_FILE,
        "Choose an image smaller than 10 MB."
    );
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
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (width, height) = decoder.dimensions();
    anyhow::ensure!(
        u64::from(width) * u64::from(height) <= 24_000_000,
        "Choose an image no larger than 24 megapixels."
    );
    let orientation = decoder.orientation()?;
    let mut decoded = DynamicImage::from_decoder(decoder)?;
    decoded.apply_orientation(orientation);
    let preview = decoded.thumbnail(1024, 1024);
    let mut png = Cursor::new(Vec::new());
    preview.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(Source {
        pixels: preview.into_rgba8(),
        image: Arc::new(Image::from_bytes(ImageFormat::Png, png.into_inner())),
    })
}

pub fn icon_image(icon: &str) -> Option<Arc<Image>> {
    let bytes = STANDARD
        .decode(icon.strip_prefix("data:image/png;base64,")?)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, bytes)))
}
pub fn face(icon: Option<&str>, name: &str, size: f32) -> Div {
    match icon.and_then(icon_image) {
        Some(image) => div()
            .size(px(size))
            .flex_none()
            .rounded_full()
            .overflow_hidden()
            .child(img(image).size_full().rounded_full()),
        None => avatar(name, size),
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
    source: Option<Source>,
    zoom: f32,
    x: f32,
    y: f32,
    drag: Option<Drag>,
    slider_drag: bool,
    slider: Rc<Cell<Bounds<Pixels>>>,
    busy: bool,
    loading: bool,
    error: String,
    _input: Subscription,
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
            _ => cx.notify(),
        });
        Self {
            icon: room.icon.clone(),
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
            loading: false,
            error: String::new(),
            _input: subscription,
        }
    }
    #[cfg(feature = "snapshot")]
    pub(crate) fn scripted(&mut self, action: &str, cx: &mut Context<Self>) {
        if let Some(path) = action.strip_prefix("room-icon=") {
            match read_image(Path::new(path)) {
                Ok(source) => {
                    self.source = Some(source);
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
        } else if action == "room-settings-cancel" {
            cx.emit(Closed);
        }
        cx.notify();
    }

    fn current_session(&self, cx: &App) -> bool {
        Shell::global(cx).read(cx).args.session == self.args.session
    }
    fn choose(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.loading {
            return;
        }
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
            let _ = this.update(cx, |this, cx| {
                this.loading = true;
                this.error.clear();
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move { read_image(&path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match result {
                    Ok(source) => {
                        this.source = Some(source);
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
        let (_, _, scale) = self.layout();
        let side = CIRCLE / scale;
        let x = (source.pixels.width() as f32 - side) / 2.0 - self.x / scale;
        let y = (source.pixels.height() as f32 - side) / 2.0 - self.y / scale;
        let side = (side.round() as u32)
            .max(1)
            .min(source.pixels.width())
            .min(source.pixels.height());
        let x = (x.round().max(0.0) as u32).min(source.pixels.width() - side);
        let y = (y.round().max(0.0) as u32).min(source.pixels.height() - side);
        let crop = image::imageops::crop_imm(&source.pixels, x, y, side, side).to_image();
        let crop = image::imageops::resize(&crop, 128, 128, image::imageops::FilterType::Lanczos3);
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
        let icon = match self.cropped() {
            Ok(icon) => icon,
            Err(e) => {
                self.error = e.to_string();
                cx.notify();
                return;
            }
        };
        self.busy = true;
        self.error.clear();
        cx.notify();
        let args = self.args.clone();
        let id = self.room.id.clone();
        cx.spawn(async move |this, cx| {
            let result = auth::request(
                &args.server,
                args.session.as_deref(),
                &format!("/rooms/{id}"),
                Some(json!({"name":name,"icon":icon})),
                "PATCH",
            )
            .await;
            let _ = this.update(cx, |this, cx| {
                if !this.current_session(cx) {
                    cx.emit(Closed);
                    return;
                }
                this.busy = false;
                match result {
                    Ok(_) => {
                        Shell::global(cx).update(cx, |s, cx| {
                            s.store.rename_room(&id, &name);
                            if let Some(room) = s.store.rooms.iter_mut().find(|r| r.id == id) {
                                room.icon = icon;
                            }
                            s.store.save();
                            cx.notify();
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
                .child(div().id("room-name-field").h(px(42.0)).px(px(12.0)).flex().items_center().rounded(px(10.0)).bg(rgb(FIELD)).border_1().border_color(rgb(LINE)).text_size(px(15.0)).child(self.input.clone())
                    .on_mouse_down(MouseButton::Left,cx.listener(|this,_,window,cx| this.input.update(cx,|i,cx| i.focus(window,cx))))))
            .when(self.owner, |el| el.when(self.source.is_none(), |el| el.child(label("Room icon")))
                .child(div().flex().flex_col().items_center().gap(px(8.0))
                    .child(if self.source.is_some() { self.crop_view(cx) } else { face(self.icon.as_deref(), &name, 88.0).into_any_element() })
                    .when(self.source.is_some(), |el| el.child(hint("Drag to position"))
                        .child(div().w_full().flex().items_center().gap(px(12.0)).child(label("Zoom")).child(slider).child(label(&format!("{}%",(self.zoom*100.0).round() as u32)))))
                    .child(div().flex().items_center().gap(px(14.0))
                        .child(button("choose-icon", if self.loading { "Opening…" } else if self.source.is_some() || self.icon.is_some() { "Change image" } else { "Choose image" },None,Kind::Secondary,enabled)
                            .on_click(cx.listener(|this,_,_,cx| this.choose(cx))))
                        .when(self.source.is_some() || self.icon.is_some(), |el| el.child(button("remove-icon","Remove",None,Kind::Secondary,enabled)
                            .on_click(cx.listener(|this,_,_,cx| { if !this.busy { this.source=None; this.icon=None; this.error.clear(); cx.notify(); } })))))
                    .when(self.source.is_none(), |el| el.child(hint("PNG, JPG or WebP · up to 10 MB")))))
            .when(!self.owner, |el| el.child(hint("This name is only for you on this computer.\nOnly the owner can change the room’s icon.")))
            .when(!self.error.is_empty(), |el| el.child(div().text_size(px(12.0)).text_color(rgb(DANGER)).child(self.error.clone())))
            .child(div().mt_auto().pt(px(16.0)).border_t_1().border_color(rgb(LINE)).flex().justify_end().gap(px(8.0))
                .child(button("cancel-room-settings","Cancel",None,Kind::Secondary,!self.busy).on_click(cx.listener(|this,_,_,cx| { if !this.busy { cx.emit(Closed); } })))
                .child(button("save-room-settings",if self.busy { "Saving…" } else { "Save changes" },None,Kind::Primary,can_save).on_click(cx.listener(|this,_,_,cx| this.save(cx)))))
            .child(tracker)
    }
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
}
