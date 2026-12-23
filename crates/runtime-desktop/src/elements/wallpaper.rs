//! The theme's `@image` wallpaper, painted into the GPUI scene at the bottom
//! of the window so GPUI's backdrop blur samples it like any other content.
//!
//! The theme stylesheet carries a `data:` JPEG in its header. GPUI loads it
//! through Discord's asset loader (the path is served by [`super::super::icons`])
//! once a tiny probe image asks for it. The probe's rendered `RenderImage` is
//! then kept, and `paint_image` is called with it at full window bounds before
//! the first primitive of every scene.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   sync::{
      Arc,
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use base64::{
   Engine,
   engine::general_purpose::STANDARD,
};

use crate::{
   elements::{
      Call,
      FOUND,
      paint::{
         HOOKS,
         IMAGE,
      },
   },
   gpui::RawAnyElement,
};

/// Path prefix the asset loader hook answers with the active theme's image.
const PREFIX: &str = "sunbird/theme-wallpaper/";
/// The probe image asks for a full window of pixels so GPUI decodes the
/// wallpaper at full resolution, while its host clips it to a tiny box.
const PROBE_W: f32 = 1920.0;
const PROBE_H: f32 = 1200.0;
/// The host's visible size.
const PROBE_VIEW_W: f32 = 13.0;
const PROBE_VIEW_H: f32 = 1.0;

struct State {
   generation: u64,
   bytes: Option<Arc<[u8]>>,
   path: Option<String>,
   width: f32,
   height: f32,
}

impl State {
   const fn new() -> Self {
      Self {
         generation: 0,
         bytes: None,
         path: None,
         width: 0.0,
         height: 0.0,
      }
   }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::new()));
/// The generation on screen, 0 when no theme image is active.
static ACTIVE: AtomicU64 = AtomicU64::new(0);
static PICTURE: OnceLock<phoenix_sigs::locate::paint::Picture> = OnceLock::new();
/// The largest quad seen from the window origin, which is the window size.
static MAX: LazyLock<Mutex<(f32, f32)>> = LazyLock::new(|| Mutex::new((0.0, 0.0)));

struct Captured {
   generation: u64,
   call: Call,
}

thread_local! {
   /// The probe's own paint call, with one strong count of its image.
   static CAPTURED: RefCell<Option<Captured>> = const { RefCell::new(None) };
   /// Whether the wallpaper was put at the bottom of this frame already, when
   /// the scene's picture list is not located. This fallback keeps the original
   /// per-present reset, so it does not separate two scenes built before one
   /// present.
   static INJECTED: Cell<bool> = const { Cell::new(false) };
   /// Guards against painting the wallpaper from inside its own paint call.
   static INJECTING: Cell<bool> = const { Cell::new(false) };
}

/// Locates the `paint_image` argument layout.
pub fn install(ix: &crate::located::LazyIndex<'_>) {
   #[cfg(x86_desktop)]
   if let Ok(picture) = crate::located::PICTURE.get(ix) {
      let _ = PICTURE.set(picture);
   }
   #[cfg(not(x86_desktop))]
   let _ = ix;
}

/// Whether a theme wallpaper is active, which needs the paint hooks.
pub fn wanted() -> bool {
   ACTIVE.load(Ordering::Acquire) != 0 && PICTURE.get().is_some()
}

/// Reads the active theme's `@image` from its stylesheet sources. Keeps the
/// existing generation when the image did not change.
pub fn publish(sources: &[String]) {
   let image = sources.iter().find_map(|css| extract(css));
   let Some((bytes, width, height)) = image else {
      clear();
      return;
   };
   let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
   if state.bytes.as_deref() == Some(bytes.as_slice()) {
      return;
   }
   state.generation = state.generation.saturating_add(1);
   let path = format!("{PREFIX}{}.jpg", state.generation);
   state.bytes = Some(bytes.into());
   state.path = Some(path);
   state.width = width;
   state.height = height;
   ACTIVE.store(state.generation, Ordering::Release);
   drop_captured();
}

fn clear() {
   let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
   if state.bytes.take().is_some() {
      state.path = None;
      state.width = 0.0;
      state.height = 0.0;
      state.generation = state.generation.saturating_add(1);
      ACTIVE.store(0, Ordering::Release);
      drop_captured();
   }
}

/// Bytes for an asset path, when it names the active theme's image.
pub fn asset(path: &str) -> Option<Arc<[u8]>> {
   let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
   if state.path.as_deref() == Some(path) {
      state.bytes.clone()
   } else {
      None
   }
}

/// A clipped host that makes GPUI load the theme image at full resolution,
/// until the rendered image is captured.
pub fn probe() -> Option<RawAnyElement> {
   let generation = ACTIVE.load(Ordering::Acquire);
   if generation == 0 || captured_current(generation) {
      return None;
   }
   let path = STATE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .path
      .clone()?;
   let mut image = crate::gpui::image_any(&path, PROBE_W, PROBE_H, 0.0)?;
   let mut frame = crate::gpui::raw_div()?;
   crate::gpui::style_div(&mut frame, |s| {
      s.set(s.at.position, crate::gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], crate::gpui::gpui_px(0.0));
      s.length(s.at.inset[1], crate::gpui::gpui_px(0.0));
      s.length(s.at.size[0], crate::gpui::gpui_px(PROBE_W));
      s.length(s.at.size[1], crate::gpui::gpui_px(PROBE_H));
   });
   if !crate::gpui::push_any(&mut frame, &mut image) {
      return None;
   }
   let mut frame = crate::gpui::div_any(frame)?;
   let mut host = crate::gpui::raw_div()?;
   crate::gpui::style_div(&mut host, |s| {
      s.set(s.at.position, crate::gpui::POSITION_ABSOLUTE);
      s.length(s.at.inset[0], crate::gpui::gpui_px(0.0));
      s.length(s.at.inset[3], crate::gpui::gpui_px(0.0));
      s.length(s.at.size[0], crate::gpui::gpui_px(PROBE_VIEW_W));
      s.length(s.at.size[1], crate::gpui::gpui_px(PROBE_VIEW_H));
      s.set(s.at.overflow_x, crate::gpui::OVERFLOW_HIDDEN);
      s.set(s.at.overflow_y, crate::gpui::OVERFLOW_HIDDEN);
   });
   if !crate::gpui::push_any(&mut host, &mut frame) {
      return None;
   }
   crate::gpui::div_any(host)
}

fn captured_current(generation: u64) -> bool {
   CAPTURED.with(|captured| {
      captured
         .borrow()
         .as_ref()
         .is_some_and(|capture| capture.generation == generation)
   })
}

/// Remembers the largest quad that starts at the window's origin, a fallback
/// for the window size when Linux has not measured one.
///
/// # Safety
/// `call` is a live `Window::paint_quad` call.
pub(super) unsafe fn note_quad(call: &Call) {
   let Some(found) = FOUND.get() else {
      return;
   };
   let Some(&at) = call.x.get(found.paints.subject[super::paint::QUAD]) else {
      return;
   };
   if at == 0 {
      return;
   }
   // SAFETY: the `&PaintQuad` this call is painting.
   let quad = unsafe { super::paint::Quad::read(at as *const u8, &found.paints.shape) };
   let [x, y, width, height] = quad.get(found.paints.shape.bounds);
   if x <= 0.5 && y <= 0.5 && width > 0.0 && height > 0.0 {
      let mut max = MAX.lock().unwrap_or_else(PoisonError::into_inner);
      max.0 = max.0.max(width);
      max.1 = max.1.max(height);
   }
}

/// Forgets the frame's wallpaper once it presented, for scenes whose picture
/// list is not located.
pub fn next_frame() {
   INJECTED.with(|injected| injected.set(false));
}

/// Keeps the probe's image when its paint call goes by.
///
/// # Safety
/// `call` is a live `Window::paint_image` call.
pub(super) unsafe fn observe(call: &Call) {
   let Some(picture) = PICTURE.get() else {
      return;
   };
   let generation = ACTIVE.load(Ordering::Acquire);
   if generation == 0 || captured_current(generation) {
      return;
   }
   let Some(&arc) = call.x.get(picture.image) else {
      return;
   };
   if arc == 0 {
      return;
   }
   let probe = picture.bounds.into_iter().any(|index| {
      let Some(&ptr) = call.x.get(index) else {
         return false;
      };
      if ptr == 0 {
         return false;
      }
      // SAFETY: the image painter's `&Bounds`, four floats.
      let [_, _, width, height] = unsafe { (ptr as *const [f32; 4]).read_unaligned() };
      probe_size(width, height)
   });
   if !probe {
      return;
   }
   // SAFETY: the picture's live `Arc`, whose strong count comes first.
   unsafe {
      std::sync::atomic::AtomicUsize::from_ptr(arc as *mut usize)
         .fetch_add(1, Ordering::Relaxed);
   }
   let previous = CAPTURED.with(|captured| {
      captured.borrow_mut().replace(Captured {
         generation,
         call: *call,
      })
   });
   if let Some(previous) = previous {
      release(&previous);
   }
   crate::modal::force_redraw();
}

/// Gives back the captured picture's strong count and forgets the capture.
fn drop_captured() {
   let captured = CAPTURED.with(|captured| captured.borrow_mut().take());
   if let Some(captured) = captured {
      release(&captured);
   }
}

/// Gives back the strong count `observe` took of the captured picture.
fn release(captured: &Captured) {
   let Some(picture) = PICTURE.get() else {
      return;
   };
   let Some(&arc) = captured.call.x.get(picture.image) else {
      return;
   };
   if arc == 0 {
      return;
   }
   // SAFETY: the picture's live `Arc`, of which the capture took one count.
   unsafe {
      std::sync::atomic::AtomicUsize::from_ptr(arc as *mut usize)
         .fetch_sub(1, Ordering::Relaxed);
   }
}

/// Whether this scene already holds the wallpaper picture put at its bottom,
/// or `None` when its picture list is not located and the per-frame flag is
/// used instead. Every paint hook injects before its original paints, so the
/// first picture in a scene is the wallpaper.
fn already_injected(window: usize) -> Option<bool> {
   let effects = FOUND.get()?.effects?;
   let scene = window.checked_add(effects.scene)?;
   // SAFETY: `window` is the live window being painted, and `scene` is its
   // live scene.
   let pictures = unsafe { crate::gpui_theme::scene_pictures_len(scene) }?;
   Some(pictures > 0)
}

/// Paints the captured theme image across the window, before the current
/// primitive, once per scene.
///
/// # Safety
/// `window` is the live window being painted.
pub(super) unsafe fn before_paint(window: usize) {
   if !wanted() || window == 0 {
      return;
   }
   if INJECTING.replace(true) {
      return;
   }
   let injected = match already_injected(window) {
      Some(injected) => injected,
      None => INJECTED.replace(true),
   };
   if !injected {
      paint_bottom(window);
   }
   INJECTING.set(false);
}

fn paint_bottom(window: usize) {
   let (Some(picture), Some(found)) = (PICTURE.get(), FOUND.get()) else {
      return;
   };
   let generation = ACTIVE.load(Ordering::Acquire);
   let Some(call) = CAPTURED.with(|captured| {
      captured
         .borrow()
         .as_ref()
         .filter(|capture| capture.generation == generation)
         .map(|capture| capture.call)
   }) else {
      return;
   };
   let measured = crate::floating_panels::window_size();
   let (width, height) = measured.unwrap_or_else(|| {
      *MAX.lock().unwrap_or_else(PoisonError::into_inner)
   });
   let (image_width, image_height) = {
      let state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
      (state.width, state.height)
   };
   if !(width.is_finite() && height.is_finite())
      || width <= 0.0
      || height <= 0.0
      || image_width <= 0.0
      || image_height <= 0.0
   {
      return;
   }
   // Cover fit: the image fills the window, cropped evenly on the long side.
   let scale = (width / image_width).max(height / image_height);
   let draw_width = image_width * scale;
   let draw_height = image_height * scale;
   let visible = [0.0_f32, 0.0, width, height];
   let image_bounds = [
      (width - draw_width) * 0.5,
      (height - draw_height) * 0.5,
      draw_width,
      draw_height,
   ];
   let corners = [0.0_f32, 0.0, 0.0, 0.0];
   let mut call = call;
   call.x[0] = window;
   call.x[picture.bounds[0]] = (&raw const visible).expose_provenance();
   call.x[picture.bounds[1]] = (&raw const image_bounds).expose_provenance();
   call.x[found.paints.subject[IMAGE]] = (&raw const corners).expose_provenance();
   let arc = call.x[picture.image];
   if arc == 0 {
      return;
   }
   // SAFETY: the picture's live `Arc`, holding the probe's count; the paint
   // takes one count of its own.
   unsafe {
      std::sync::atomic::AtomicUsize::from_ptr(arc as *mut usize)
         .fetch_add(1, Ordering::Relaxed);
   }
   // SAFETY: the window being painted, with the captured call's image and
   // frame number and our own rectangles and corners.
   let _ = unsafe { HOOKS[IMAGE].pass(&call) };
}

/// Whether measured image bounds are the full-size probe, allowing for the
/// layout and display scale GPUI paints it at.
fn probe_size(width: f32, height: f32) -> bool {
   (PROBE_W * 0.75..=PROBE_W * 1.25).contains(&width)
      && (PROBE_H * 2.0 / 3.0..=PROBE_H * 1.25).contains(&height)
}

/// The JPEG dimensions from its SOF marker.
fn jpeg_size(jpeg: &[u8]) -> Option<(f32, f32)> {
   if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 {
      return None;
   }
   let mut at = 2;
   while at + 3 < jpeg.len() {
      if jpeg[at] != 0xFF {
         at += 1;
         continue;
      }
      let marker = jpeg[at + 1];
      at += 2;
      match marker {
         0xD8 | 0x01 | 0xD9 | 0xDA | 0xD0..=0xD7 => {
            if marker == 0xD9 || marker == 0xDA {
               break;
            }
            continue;
         },
         _ => {},
      }
      if at + 2 > jpeg.len() {
         break;
      }
      let length = usize::from(u16::from_be_bytes([jpeg[at], jpeg[at + 1]]));
      if length < 2 || at + length > jpeg.len() {
         break;
      }
      if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
         if length < 7 {
            break;
         }
         let height = u16::from_be_bytes([jpeg[at + 3], jpeg[at + 4]]);
         let width = u16::from_be_bytes([jpeg[at + 5], jpeg[at + 6]]);
         return Some((f32::from(width), f32::from(height)));
      }
      at += length;
   }
   None
}

/// The base64 JPEG in an `@image` header tag.
fn extract(css: &str) -> Option<(Vec<u8>, f32, f32)> {
   let mut from = 0;
   while let Some(found) = css[from..].find("@image") {
      let at = from + found;
      let after = &css[at + "@image".len()..];
      if after
         .chars()
         .next()
         .is_some_and(char::is_whitespace)
      {
         let rest = after.trim_start();
         let end = rest
            .find(|c: char| c.is_ascii_whitespace() || c == '*')
            .unwrap_or(rest.len());
         let url = &rest[..end];
         if let Some(payload) = url.strip_prefix("data:image/jpeg;base64,")
            && let Ok(bytes) = STANDARD.decode(payload)
            && let Some((width, height)) = jpeg_size(&bytes)
         {
            return Some((bytes, width, height));
         }
         return None;
      }
      from = at + "@image".len();
   }
   None
}

#[cfg(test)]
mod tests {
   use super::{
      PROBE_H,
      PROBE_W,
      extract,
      jpeg_size,
      probe_size,
   };

   #[test]
   fn reads_jpeg_dimensions_and_at_image() {
      // SOI, SOF0 with height 2 and width 3.
      let jpeg = [
         0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x02, 0x00, 0x03, 0x01, 0x01, 0x11,
         0x00, 0xFF, 0xD9,
      ];
      assert_eq!(jpeg_size(&jpeg), Some((3.0, 2.0)));
   }

   #[test]
   fn ignores_stylesheets_without_the_image_header() {
      assert!(extract("/* @name x */\n:root { --a: 1; }").is_none());
   }

   #[test]
   fn probe_bounds_accept_the_full_size_image_only() {
      assert!(probe_size(PROBE_W, PROBE_H));
      assert!(probe_size(PROBE_W * 1.2, PROBE_H * 1.2));
      assert!(!probe_size(PROBE_W * 0.5, PROBE_H * 0.5));
      assert!(!probe_size(13.0, 1.0));
   }
}
