//! `backdrop-filter: blur(<length>)` on a container: the element's own
//! background box blurs what is behind it, clipped to its corner radii.
//!
//! GPUI's scene keeps effect layers between a push and a pop. A layer pushed
//! around the element's background quad, with the backdrop blur set and no
//! content blur, composites the quad over a blurred copy of what is behind it.

use std::cell::{
   Cell,
   RefCell,
};

use phoenix_themes::elements::{
   Sheet,
   props::{
      Len,
      Prop,
   },
   selector::{
      Level,
      NameSet,
      Target,
   },
};

use crate::elements::{
   FOUND,
   path::{
      DEEPEST,
      Stack,
   },
   paint::Quad,
};

/// Size of Discord's `EffectLayer`.
const LAYER: usize = 0xb8;

/// Number of back-to-back layers pushed around one blurred background quad.
/// GPUI's composite keeps the backdrop's alpha, and a translucent window has
/// little alpha in its scene, so one pass leaves the sharp scene showing
/// through. A second pass composites the blur over the first and covers it.
const PASSES: usize = 2;

/// `EffectLayer` fields, in bytes from its start.
const TAG: usize = 0x00;
const RADIUS: usize = 0x04;
const CORNERS: usize = 0x08;
const MASK_KIND: usize = 0x18;
const BOUNDS: usize = 0x80;
const MASK: usize = 0x90;
const OPACITY: usize = 0xa0;
const CONTENT_BLUR: usize = 0xa4;
const SATURATION: usize = 0xa8;
const BRIGHTNESS: usize = 0xac;
const SUPPORT: usize = 0xb0;
const PADDING: usize = 0xb4;

struct Open {
   scene:  usize,
   push:   usize,
   pop:    usize,
   radius: f32,
   left:   usize,
   layer:  [u8; LAYER],
}

thread_local! {
   /// The layer prepared for the quad being painted, while its passes run.
   static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
   /// Whether the first backdrop blur has been logged.
   static REPORTED: Cell<bool> = const { Cell::new(false) };
   /// The last blur matched for a sheet generation and stack.
   static MEMO: RefCell<Memo> = const { RefCell::new(Memo::new()) };
}

struct Memo {
   sheet:  u64,
   len:    usize,
   last:   Vec<u8>,
   names:  Vec<Box<[u8]>>,
   length: Option<Len>,
}

impl Memo {
   const fn new() -> Self {
      Self {
         sheet: 0,
         len: 0,
         last: Vec::new(),
         names: Vec::new(),
         length: None,
      }
   }
}

/// Whether any rule of `sheet` blurs a backdrop, which needs the quad hook.
pub fn wanted(sheet: &Sheet) -> bool {
   sheet.rules.iter().any(|rule| {
      rule
         .props
         .iter()
         .any(|prop| matches!(prop, Prop::BackdropFilter(Len::Px(px) | Len::Dpx(px)) if *px > 0.0))
   })
}

/// Prepares the effect layers for the background quad about to be painted,
/// when a container rule matching the current names blurs its backdrop.
/// Returns the number of passes to paint around it: zero for none.
///
/// # Safety
/// `x` are the arguments of `Window::paint_quad`: a live window and its
/// `&PaintQuad`.
pub unsafe fn open(x: &[usize; 8]) -> usize {
   OPEN.with(|open| *open.borrow_mut() = None);
   let window = x[0];
   if window == 0 || x[1] == 0 {
      return 0;
   }
   let Some(sheet) = super::in_effect().filter(|sheet| sheet.blur) else {
      return 0;
   };
   let Some(found) = FOUND.get() else {
      return 0;
   };
   let Some(effects) = found.effects else {
      return 0;
   };
   let Some(scale_at) = found.paints.scale else {
      return 0;
   };
   let Some(quad_at) = x.get(found.paints.subject[super::paint::QUAD]).copied() else {
      return 0;
   };
   // SAFETY: the window being painted.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return 0;
   };
   // SAFETY: the `&PaintQuad` this call is painting, of the shape `paints` read.
   let quad = unsafe { Quad::read(quad_at as *const u8, &found.paints.shape) };
   if !quad.filled() {
      return 0;
   }
   let Some(radius) = blur(&sheet, sheet.generation, stack) else {
      return 0;
   };
   let [x, y, width, height] = quad.get(found.paints.shape.bounds);
   if width <= 0.0 || height <= 0.0 {
      return 0;
   }
   // SAFETY: `scale` is a window field holding its scale factor, and the
   // window is live.
   let scale = unsafe {
      (window as *const u8)
         .add(scale_at)
         .cast::<f32>()
         .read_unaligned()
   };
   if !scale.is_finite() || !(0.25..=8.0).contains(&scale) {
      return 0;
   }
   let radius = radius * scale;
   // Bounds and clip are device-pixel boxes: round the near edges down and
   // the far edges up, so the layer covers every pixel the quad does.
   let bounds = snapped(x, y, width, height, scale);
   let limit = bounds[2].min(bounds[3]) * 0.5;
   let radii = quad
      .get(found.paints.shape.corner_radii)
      .map(|radius| (radius * scale).clamp(0.0, limit));
   // SAFETY: the live window being painted, and the content mask field
   // `paints` located.
   let mask = unsafe { content_mask(found.paints.clips, window, scale) }.unwrap_or(bounds);
   if mask[2] <= 0.0
      || mask[3] <= 0.0
      || (bounds[0] + bounds[2] <= mask[0])
      || (mask[0] + mask[2] <= bounds[0])
      || (bounds[1] + bounds[3] <= mask[1])
      || (mask[1] + mask[3] <= bounds[1])
   {
      return 0;
   }
   let Some(scene) = window.checked_add(effects.scene) else {
      return 0;
   };
   let layer = encode(radius, radii, bounds, mask);
   if !REPORTED.try_with(|reported| reported.replace(true)).unwrap_or(true) {
      log::info!("element rules: backdrop blur {radius} at {bounds:?}");
   }
   OPEN.with(|open| {
      *open.borrow_mut() = Some(Open {
         scene,
         push: effects.push,
         pop: effects.pop,
         radius,
         left: PASSES,
         layer,
      });
   });
   PASSES
}

/// Pushes the prepared effect layer for the next pass around the quad.
///
/// # Safety
/// `open` returned a positive count for the current quad, and `end` ran for
/// each earlier pass.
pub unsafe fn begin() {
   OPEN.with(|open| {
      let open = open.borrow();
      let Some(state) = open.as_ref() else {
         return;
      };
      // SAFETY: a live scene and a valid `EffectLayer` for the duration of the
      // call.
      let call: extern "C" fn(usize, *const u8) = unsafe { std::mem::transmute(state.push) };
      call(state.scene, state.layer.as_ptr());
      // SAFETY: the live scene's push record vector, pushed just above.
      unsafe {
         let ptr = (state.scene as *const u8).add(0x628).cast::<usize>().read_unaligned();
         let len = (state.scene as *const u8).add(0x630).cast::<usize>().read_unaligned();
         if ptr != 0 && len != 0 {
            let rec = (ptr as *const u8).add((len - 1) * 0x30);
            let stored = rec.add(0x2c).cast::<f32>().read_unaligned();
            let corners = core::slice::from_raw_parts(rec.cast::<f32>(), 4);
            log::info!("backdrop pushed radius {} stored {stored} rec {corners:?}", state.radius);
         }
      }
   });
}

/// Pops the effect layer of one pass and clears the prepared layers after the
/// last one.
///
/// # Safety
/// `begin` ran for this pass, after the quad of the pass was painted.
pub unsafe fn end() {
   OPEN.with(|open| {
      let mut open = open.borrow_mut();
      let Some(state) = open.as_mut() else {
         return;
      };
      // SAFETY: the scene `begin` pushed a layer on.
      let call: extern "C" fn(usize) = unsafe { std::mem::transmute(state.pop) };
      call(state.scene);
      state.left = state.left.saturating_sub(1);
      if state.left == 0 {
         *open = None;
      }
   });
}

/// The last backdrop blur length of the container rules matching the current
/// names, if any.
fn blur(sheet: &Sheet, generation: u64, stack: Stack<'_>) -> Option<f32> {
   let length = blur_len(sheet, generation, stack)?;
   let radius = match length {
      Len::Px(px) => super::layout::at_zoom(px),
      Len::Dpx(px) => px,
      Len::Fraction(_) | Len::Auto => return None,
   };
   (radius > 0.0).then_some(radius)
}

/// The last backdrop blur length matching the stack, cached by sheet generation
/// and stack names.
fn blur_len(sheet: &Sheet, generation: u64, stack: Stack<'_>) -> Option<Len> {
   let len = stack.len();
   if len == 0 {
      return None;
   }
   let last = stack.name(len - 1).unwrap_or(&[]);
   let names = || stack.names(0).take(DEEPEST);
   MEMO
      .try_with(|memo| {
         let mut memo = memo.borrow_mut();
         if memo.sheet == generation
            && memo.len == len
            && memo.last.as_slice() == last
            && names().eq(memo.names.iter().map(|name| &**name))
         {
            return memo.length;
         }
         let mut present = NameSet::default();
         names().for_each(|name| present.insert_name(name));
         let mut levels = names()
            .map(|name| Level {
               name,
               place: None,
               target: Target::Div,
               container: false,
            })
            .collect::<Vec<_>>();
         if last.is_empty() {
            levels.push(Level {
               name: &[],
               place: None,
               target: Target::Div,
               container: true,
            });
         } else if let Some(level) = levels.last_mut() {
            level.container = true;
         }
         let mut length = None;
         for number in sheet.index.candidates(last) {
            let rule = &sheet.rules[number as usize];
            if present.contains(&rule.required)
               && rule.selector.matches(&levels)
               && let Some(Prop::BackdropFilter(blur)) = rule
                  .props
                  .iter()
                  .rev()
                  .find(|prop| matches!(prop, Prop::BackdropFilter(_)))
            {
               length = Some(*blur);
            }
         }
         memo.sheet = generation;
         memo.len = len;
         memo.last = last.to_vec();
         memo.names = names().map(Box::from).collect();
         memo.length = length;
         length
      })
      .ok()
      .flatten()
}

/// The element bounds in device pixels, with the near edges rounded down and
/// the far edges rounded up.
fn snapped(x: f32, y: f32, width: f32, height: f32, scale: f32) -> [f32; 4] {
   let left = (x * scale).floor();
   let top = (y * scale).floor();
   let right = ((x + width) * scale).ceil();
   let bottom = ((y + height) * scale).ceil();
   [left, top, right - left, bottom - top]
}

/// The window's current content mask in device pixels, if the window keeps
/// its stack of content masks.
///
/// # Safety
/// `window` is the live window being painted, and `offset` is the content
/// mask stack field the paint locator found.
unsafe fn content_mask(offset: Option<usize>, window: usize, scale: f32) -> Option<[f32; 4]> {
   let offset = isize::try_from(offset?).ok()?;
   // SAFETY: the live window's content mask stack, as `vec_of` checks it.
   let (masks, len) = unsafe { crate::folder_column::vec_of(window as *const u8, offset) }?;
   if len == 0 {
      return None;
   }
   // SAFETY: the last entry is one 16-byte content mask, in logical pixels.
   let mask = unsafe {
      masks
         .add((len - 1) * 16)
         .cast::<[f32; 4]>()
         .read_unaligned()
   };
   let mask = mask.map(|value| value * scale);
   (mask.iter().all(|value| value.is_finite()) && mask[2] > 0.0 && mask[3] > 0.0).then_some(mask)
}

/// Builds a backdrop blur `EffectLayer` from physical radius, corner radii,
/// bounds and content mask.
fn encode(radius: f32, radii: [f32; 4], bounds: [f32; 4], mask: [f32; 4]) -> [u8; LAYER] {
   let mut layer = [0u8; LAYER];
   // Tag 1 adds the backdrop blur pass.
   layer[TAG..TAG + 4].copy_from_slice(&1u32.to_ne_bytes());
   put(&mut layer, RADIUS, radius);
   layer[MASK_KIND..MASK_KIND + 4].copy_from_slice(&u32::MAX.to_ne_bytes());
   for (index, value) in radii.into_iter().enumerate() {
      put(&mut layer, CORNERS + index * 4, value);
   }
   for (index, value) in bounds.into_iter().enumerate() {
      put(&mut layer, BOUNDS + index * 4, value);
      put(&mut layer, MASK + index * 4, mask[index]);
   }
   put(&mut layer, OPACITY, 1.0);
   // A zero content blur sigma keeps the layer on the backdrop path.
   put(&mut layer, CONTENT_BLUR, 0.0);
   put(&mut layer, SATURATION, 1.0);
   put(&mut layer, BRIGHTNESS, 1.0);
   put(&mut layer, SUPPORT, 0.0);
   put(&mut layer, PADDING, 0.0);
   if let Ok(overrides) = std::env::var("SUNBIRD_BLUR_OVERRIDE") {
      for pair in overrides.split(',') {
         let Some((name, value)) = pair.split_once('=') else {
            continue;
         };
         let Ok(value) = value.parse::<f32>() else {
            continue;
         };
         match name {
            "tag" => layer[TAG..TAG + 4].copy_from_slice(&(value as u32).to_ne_bytes()),
            "radius" => put(&mut layer, RADIUS, value),
            "a4" => put(&mut layer, CONTENT_BLUR, value),
            "a8" => put(&mut layer, SATURATION, value),
            "ac" => put(&mut layer, BRIGHTNESS, value),
            "b0" => put(&mut layer, SUPPORT, value),
            "b4" => put(&mut layer, PADDING, value),
            _ => {},
         }
      }
   }
   layer
}

fn put(layer: &mut [u8; LAYER], at: usize, value: f32) {
   layer[at..at + 4].copy_from_slice(&value.to_ne_bytes());
}

#[cfg(test)]
mod tests {
   use phoenix_themes::{
      ThemeSpec,
      elements::props::Len,
   };

   use crate::elements::path::tests::stack as stack_bytes;

   use super::{
      BOUNDS,
      BRIGHTNESS,
      CONTENT_BLUR,
      CORNERS,
      MASK,
      MASK_KIND,
      OPACITY,
      PADDING,
      RADIUS,
      SATURATION,
      SUPPORT,
      TAG,
      Stack,
      blur,
      blur_len,
      encode,
      snapped,
   };

   #[test]
   fn blur_matches_by_names_and_takes_the_last_rule() {
      let sheet = ThemeSpec::parse_css(
         "#b { backdrop-filter: blur(2px); }\n#a #b { backdrop-filter: blur(8px); }\n#c { \
          backdrop-filter: none; }",
      )
      .elements()
      .dark;
      let bytes = stack_bytes(&[Some("a"), Some("b")]);
      let stack = Stack::new(&bytes);
      assert_eq!(blur_len(&sheet, 1, stack), Some(Len::Px(8.0)));
      let bytes = stack_bytes(&[Some("a"), Some("c")]);
      let stack = Stack::new(&bytes);
      assert_eq!(blur_len(&sheet, 1, stack), Some(Len::Px(0.0)));
      assert_eq!(blur(&sheet, 1, stack), None);
      let bytes = stack_bytes(&[Some("other")]);
      let stack = Stack::new(&bytes);
      assert_eq!(blur_len(&sheet, 1, stack), None);
   }

   fn f32_at(layer: &[u8; super::LAYER], at: usize) -> f32 {
      f32::from_ne_bytes(layer[at..at + 4].try_into().unwrap())
   }

   #[test]
   fn layer_blurs_the_backdrop_with_snapped_bounds_and_zero_content_blur() {
      let bounds = snapped(10.2, 20.7, 100.4, 50.1, 1.5);
      assert_eq!(bounds, [15.0, 31.0, 151.0, 76.0]);
      let limit = bounds[2].min(bounds[3]) * 0.5;
      let radii = [8.0_f32, 50.0, -2.0, 20.0].map(|radius| radius.clamp(0.0, limit));
      assert_eq!(radii, [8.0, 38.0, 0.0, 20.0]);
      let mask = [0.0, 0.0, 200.0, 200.0];
      let layer = encode(45.0, radii, bounds, mask);
      assert_eq!(u32::from_ne_bytes(layer[TAG..TAG + 4].try_into().unwrap()), 1);
      assert_eq!(f32_at(&layer, RADIUS), 45.0);
      assert_eq!(
         u32::from_ne_bytes(layer[MASK_KIND..MASK_KIND + 4].try_into().unwrap()),
         u32::MAX
      );
      assert_eq!(f32_at(&layer, OPACITY), 1.0);
      assert_eq!(f32_at(&layer, CONTENT_BLUR), 0.0);
      assert_eq!(f32_at(&layer, SATURATION), 1.0);
      assert_eq!(f32_at(&layer, BRIGHTNESS), 1.0);
      assert_eq!(f32_at(&layer, SUPPORT), 0.0);
      assert_eq!(f32_at(&layer, PADDING), 0.0);
      for index in 0..4 {
         assert_eq!(f32_at(&layer, CORNERS + index * 4), radii[index]);
         assert_eq!(f32_at(&layer, BOUNDS + index * 4), bounds[index]);
         assert_eq!(f32_at(&layer, MASK + index * 4), mask[index]);
      }
   }
}
