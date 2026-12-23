//! Rules for what an element paints (`::text`, `::icon`, `::image`, `::box`),
//! applied as GPUI paints it. Text, icons and images have no style of their
//! own: their element hands GPUI a finished color or set of corners. Each of
//! `Window`'s paint functions is hooked, and inside a matching element its
//! argument is swapped for a changed copy. Of Discord's memory only the clip of
//! a marker in the server row is written, until the marker is painted.
//!
//! The window's ID stack is as valid while painting as during layout, so a
//! selector is matched against the names on it.

use std::cell::{
   Cell,
   LazyCell,
   RefCell,
};

use phoenix_sigs::{
   layout,
   locate::paint::QuadShape,
};
use phoenix_themes::elements::{
   Sheet,
   props::{
      Edges,
      Len,
      Prop,
   },
   selector::{
      Level,
      NameSet,
      Target,
   },
};

use crate::{
   elements::{
      Call,
      FOUND,
      Hook,
      guard,
      layout::at_zoom,
      path::{
         DEEPEST,
         Stack,
      },
      sheet,
      tint,
   },
   mana_theme::color_to_hsla,
};

/// The four hooks, in the order of `Paints::subject`.
const GLYPH: usize = 0;
pub const IMAGE: usize = 1;
const SVG: usize = 2;
pub const QUAD: usize = 3;
const ENDINGS: [Target; 4] = [Target::Text, Target::Image, Target::Icon, Target::Box];

pub static HOOKS: [Hook; 4] = [
   hook!("paint glyph", painted::<GLYPH>),
   hook!("paint image", painted::<IMAGE>),
   #[cfg(all(windows, target_arch = "x86_64"))]
   hook!("paint svg", painted_svg, ninth),
   #[cfg(not(all(windows, target_arch = "x86_64")))]
   hook!("paint svg", painted::<SVG>),
   hook!("paint quad", painted::<QUAD>),
];

type Floats = [f32; 4];

thread_local! {
   /// What a hooked call reads in place of Discord's own argument.
   static FLOATS: Cell<Floats> = const { Cell::new([0.0; 4]) };
   static QUAD_COPY: Cell<[u8; layout::PAINT_QUAD_CAP]> =
      const { Cell::new([0; layout::PAINT_QUAD_CAP]) };
   /// The near-clear copy of the quad a blur pass paints.
   static CLEAR_COPY: Cell<[u8; layout::PAINT_QUAD_CAP]> =
      const { Cell::new([0; layout::PAINT_QUAD_CAP]) };
   /// The rules each hook matched for the names on the last ID stack it saw.
   /// The glyphs of one run of text come one after another under the same
   /// stack.
   static MEMO: RefCell<[Memo; 4]> = RefCell::new(Default::default());
}

#[derive(Default)]
struct Memo {
   /// The generation of the rules in effect the memo is of.
   sheet: u64,
   /// Copied, since a name the stack held may be gone by the next call.
   names: Vec<Box<[u8]>>,
   rules: Vec<u32>,
}

/// # Safety
/// `call` is Discord's, of the paint function `KIND`.
unsafe fn painted<const KIND: usize>(call: Call) -> usize {
   // SAFETY: the caller's call of this painter.
   unsafe { paint_with::<KIND>(call, |call| HOOKS[KIND].pass(call)) }
}

/// # Safety
/// `call` is the SVG painter's call. Only the shared scene layout puts a
/// ninth argument at the address supplied by `win64::enter`.
#[cfg(all(windows, target_arch = "x86_64"))]
unsafe fn painted_svg(call: Call, ninth: *const usize) -> usize {
   if !FOUND.get().is_some_and(|found| found.paints.svg_ninth) {
      // SAFETY: the ordinary eight-place SVG layout.
      return unsafe { painted::<SVG>(call) };
   }
   // SAFETY: the locator verified nine places. The caller's stack slot
   // remains live until this synchronous call returns.
   unsafe {
      paint_with::<SVG>(call, |call| {
         super::win64::forward(HOOKS[SVG].original(), call, ninth)
      })
   }
}

/// # Safety
/// `call` belongs to the painter of `KIND`, and `pass` forwards the call to it.
unsafe fn paint_with<const KIND: usize>(
   mut call: Call,
   pass: impl Fn(&Call) -> usize,
) -> usize {
   #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
   {
      let mut done = false;
      // SAFETY: the caller's call, of `KIND`.
      guard("painting a lens", || {
         done = unsafe { super::lens::paint(KIND, &call) }
      });
      if done {
         return 0;
      }
   }
   let mut clip = None;
   guard("painting", || {
      if KIND == QUAD {
         // SAFETY: `paint_quad`'s own arguments, decoded by `paints`.
         clip = unsafe { turn_marker(&mut call.x) };
         // SAFETY: as above.
         unsafe { tell_header_icons(&call.x) };
      }
      if KIND == GLYPH && let Some(found) = FOUND.get() {
         let slot = found.paints.subject[GLYPH];
         if call.x[slot] != 0 && super::gradient::registered() {
            // SAFETY: paint_glyph reads a four-float HSLA from this argument.
            let color = unsafe { (call.x[slot] as *const Floats).read_unaligned() };
            // SAFETY: the live window of this glyph.
            if let Some(tint) = unsafe {
               super::gradient::glyph(call.x[0], call.float(0, 1), call.float(1, 1), color)
            } {
               call.x[slot] = FLOATS.with(|cell| {
                  cell.set(tint);
                  cell.as_ptr() as usize
               });
            }
         }
      }
      // SAFETY: `Window`'s paint function's own arguments, decoded by `paints`.
      unsafe { repaint(KIND, &mut call.x) };
   });
   let passes = if KIND == QUAD {
      // SAFETY: `paint_quad`'s own arguments, and the quad is about to be painted.
      unsafe { super::blur::open(&call.x) }
   } else {
      0
   };
   let out = if passes == 0 {
      pass(&call)
   } else {
      // Each pass after the first composites the blur over the one before, so
      // the sharp backdrop below no longer shows through a translucent window.
      // Earlier passes paint a nearly clear copy of the quad; the last paints
      // the quad as Discord made it, over the stacked blur.
      let mut clear = call;
      if let Some(found) = FOUND.get() {
         let slot = found.paints.subject[QUAD];
         let at = call.x[slot];
         if at != 0 {
            // SAFETY: the `&PaintQuad` this call is painting.
            let mut quad = unsafe { Quad::read(at as *const u8, &found.paints.shape) };
            quad.clear();
            clear.x[slot] = CLEAR_COPY.with(|cell| {
               cell.set(quad.bytes);
               cell.as_ptr() as usize
            });
         }
      }
      let mut out = 0;
      for index in 0..passes {
         // SAFETY: blocked in the same `Window::paint_quad` call `open` saw,
         // and `end` closes every earlier pass.
         unsafe { super::blur::begin() };
         out = if index + 1 == passes {
            pass(&call)
         } else {
            pass(&clear)
         };
         // SAFETY: right after painting the quad inside this pass's layer.
         unsafe { super::blur::end() };
      }
      out
   };
   if let Some((at, clip)) = clip {
      // SAFETY: the window's own clip, which painting a quad neither moves nor
      // drops.
      unsafe { at.write_unaligned(clip) };
   }
   out
}

/// Points the call's argument at a changed copy when rules match.
///
/// # Safety
/// `x` are the arguments of the hooked paint function `kind`.
unsafe fn repaint(kind: usize, x: &mut [usize; 8]) {
   let window = x[0];
   #[cfg(x86_desktop)]
   if kind == IMAGE
      && super::gray::wanted()
      // SAFETY: the window being painted.
      && let Some(stack) = FOUND.get().and_then(|found| unsafe { found.stack(window) })
   {
      // SAFETY: the caller's arguments of `paint_image`.
      unsafe { super::gray::paint(stack, x) };
   }
   let wanted = |sheet: &Sheet| sheet.index.any_ending_in(ENDINGS[kind]);
   let (Some(sheet), Some(found)) = (sheet(wanted), FOUND.get()) else {
      return;
   };
   // SAFETY: the window being painted.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return;
   };
   let subject = found.paints.subject[kind];
   let _ = MEMO.try_with(|memo| {
      let mut memo = memo.borrow_mut();
      let memo = &mut memo[kind];
      matched(memo, &sheet, sheet.generation, kind, stack);
      let props = memo.rules.iter().flat_map(|&rule| sheet.rules[rule as usize].props.iter());
      if memo.rules.is_empty() || x[subject] == 0 {
         return;
      }
      if kind == QUAD {
         // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
         let host = unsafe { Quad::read(x[subject] as *const u8, &found.paints.shape) };
         let mut quad = host;
         for prop in props {
            restyle(&mut quad, &host, prop);
         }
         x[subject] = QUAD_COPY.with(|cell| {
            cell.set(quad.bytes);
            cell.as_ptr() as usize
         });
         return;
      }
      // SAFETY: the color or corner radii the function reads, four floats.
      let mut floats = unsafe { (x[subject] as *const Floats).read_unaligned() };
      for prop in props {
         match prop {
            Prop::TextColor(color) => floats = color_to_hsla(*color, None),
            Prop::Edge(Edges::Radius, corner, len) => set(&mut floats, *corner, px(*len)),
            _ => {},
         }
      }
      x[subject] = FLOATS.with(|cell| {
         cell.set(floats);
         cell.as_ptr() as usize
      });
   });
}

/// Points the call's quad at a turned copy when it is the marker of an entry
/// in the server row, and lets it out of its box, which clips it. What it
/// returns puts the clip back.
///
/// # Safety
/// `x` are the arguments of `paint_quad`.
#[expect(
   clippy::cast_ptr_alignment,
   reason = "vec_of requires eight-byte alignment"
)]
unsafe fn turn_marker(x: &mut [usize; 8]) -> Option<(*mut Floats, Floats)> {
   let found = FOUND.get().filter(|_| crate::rail_row::active())?;
   let subject = found.paints.subject[QUAD];
   let stack = found.paints.clips?;
   if x[0] == 0 || x[subject] == 0 {
      return None;
   }
   // SAFETY: the decoded field is the pointer in the live window's clip Vec.
   let (clips, len) =
      unsafe { crate::folder_column::vec_of(x[0] as *const u8, isize::try_from(stack).ok()?) }?;
   if !(2..=DEEPEST).contains(&len) {
      return None;
   }
   let clips = clips.cast_mut().cast::<Floats>();
   // SAFETY: the last two of the stack's entries, of 16 bytes each.
   let (at, clip, outer) = unsafe {
      let at = clips.add(len - 1);
      (at, at.read_unaligned(), at.sub(1).read_unaligned())
   };
   // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
   let mut quad = unsafe { Quad::read(x[subject] as *const u8, &found.paints.shape) };
   let shape = quad.shape;
   let bounds = crate::rail_row::turned(quad.get(shape.bounds), clip)?;
   // SAFETY: the window being painted.
   let in_row = unsafe { found.stack(x[0]) }?
      .names(0)
      .any(|name| name == crate::rail_row::ID.as_bytes());
   if !in_row || !quad.filled() || quad.bordered() {
      return None;
   }
   // A quarter turn to the left: the top right corner is the top left one.
   let mut radii = quad.get(shape.corner_radii);
   radii.rotate_left(1);
   quad.set(shape.bounds, bounds);
   quad.set(shape.corner_radii, radii);
   x[subject] = QUAD_COPY.with(|cell| {
      cell.set(quad.bytes);
      cell.as_ptr() as usize
   });
   // SAFETY: the stack's last entry, as above.
   unsafe { at.write_unaligned(outer) };
   Some((at, clip))
}

/// Brings `memo` up to date with the rules of `sheet`, of `generation`,
/// ending in hook `kind`'s target that match the names on `stack`.
fn matched(memo: &mut Memo, sheet: &Sheet, generation: u64, kind: usize, stack: Stack<'_>) {
   let names = || stack.names(0).take(DEEPEST);
   if memo.sheet == generation && names().eq(memo.names.iter().map(|name| &**name)) {
      return;
   }
   memo.sheet = generation;
   memo.names = names().map(Box::from).collect();
   memo.rules.clear();
   let mut present = NameSet::default();
   names().for_each(|name| present.insert_name(name));
   let path = LazyCell::new(|| {
      let level = |name, target| {
         Level {
            name,
            target,
            container: false,
            ..Level::EMPTY
         }
      };
      names()
         .map(|name| level(name, Target::Div))
         .chain([level(&[], ENDINGS[kind])])
         .collect::<Vec<_>>()
   });
   memo
      .rules
      .extend(sheet.index.ending_in(ENDINGS[kind]).filter(|&number| {
         let rule = &sheet.rules[number as usize];
         present.contains(&rule.required) && rule.selector.matches(&path)
      }));
}

/// The pixels a length of a painted part comes to: `px` follow Discord's
/// zoom, `dpx` do not.
fn px(len: Len) -> Option<f32> {
   match len {
      Len::Px(px) => Some(at_zoom(px)),
      Len::Dpx(px) => Some(px),
      Len::Fraction(_) | Len::Auto => None,
   }
}

fn set(sides: &mut Floats, side: u8, value: Option<f32>) {
   if let Some(value) = value {
      sides[usize::from(side)] = value;
   }
}

/// Tells the header icons plugins hear clicks on where this quad is.
///
/// # Safety
/// `x` are the arguments of `paint_quad`.
unsafe fn tell_header_icons(x: &[usize; 8]) {
   if !crate::double_click::wasm_clicks() {
      return;
   }
   let Some(found) = FOUND.get() else {
      return;
   };
   let quad = x[found.paints.subject[QUAD]] as *const u8;
   if quad.is_null() {
      return;
   }
   let shape = &found.paints.shape;
   // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
   let [color, bounds] = [shape.solid(), shape.bounds]
      .map(|at| unsafe { quad.add(at).cast::<Floats>().read_unaligned() });
   crate::double_click::quad_painted(color, bounds);
}

/// A copy of a `PaintQuad`, its parts where `shape` has them.
#[derive(Clone, Copy)]
pub(super) struct Quad {
   bytes: [u8; layout::PAINT_QUAD_CAP],
   shape: &'static QuadShape,
}

impl Quad {
   const fn empty(shape: &'static QuadShape) -> Self {
      Self {
         bytes: [0; layout::PAINT_QUAD_CAP],
         shape,
      }
   }

   /// # Safety
   /// `at` points to a `PaintQuad` of `shape`.
   pub(super) const unsafe fn read(at: *const u8, shape: &'static QuadShape) -> Self {
      let mut quad = Self::empty(shape);
      // SAFETY: the caller's quad, `shape.bytes` long, which the locator
      // checked fits the copy.
      unsafe { std::ptr::copy_nonoverlapping(at, quad.bytes.as_mut_ptr(), shape.bytes) };
      quad
   }

   pub(super) fn get(&self, at: usize) -> Floats {
      std::array::from_fn(|index| {
         let word = self.bytes[at + index * 4..at + index * 4 + 4].try_into().unwrap_or_default();
         f32::from_ne_bytes(word)
      })
   }

   fn set(&mut self, at: usize, value: Floats) {
      for (index, float) in value.iter().enumerate() {
         self.bytes[at + index * 4..at + index * 4 + 4].copy_from_slice(&float.to_ne_bytes());
      }
   }

   pub(super) fn filled(&self) -> bool {
      let background = self.shape.background;
      self.bytes[background..background + 4] != [0; 4] || self.get(self.shape.solid())[3] > 0.0
   }

   /// Leaves a nearly clear solid box of the same bounds and corners, so a
   /// blur pass still has a quad to paint while it adds no visible tint.
   fn clear(&mut self) {
      let shape = self.shape;
      self.bytes[shape.background..shape.background + layout::BACKGROUND].fill(0);
      self.set(shape.solid(), [0.0, 0.0, 0.0, super::layout::BACKDROP_ALPHA]);
      self.set(shape.border_widths, [0.0; 4]);
      self.set(shape.border_color, [0.0; 4]);
   }

   fn bordered(&self) -> bool {
      self.get(self.shape.border_widths).iter().any(|&width| width > 0.0)
   }
}

/// Sets a part of `quad` whether it has it or not.
fn put(quad: &mut Quad, prop: &Prop) {
   let shape = quad.shape;
   match prop {
      Prop::Background(color) => quad.set(shape.solid(), color_to_hsla(*color, None)),
      Prop::BorderColor(color) => quad.set(shape.border_color, color_to_hsla(*color, None)),
      Prop::Edge(Edges::BorderWidth | Edges::Radius, side, len) => {
         let at = if matches!(prop, Prop::Edge(Edges::Radius, ..)) {
            shape.corner_radii
         } else {
            shape.border_widths
         };
         let mut values = quad.get(at);
         set(&mut values, *side, px(*len));
         quad.set(at, values);
      },
      _ => {},
   }
}

/// One `::box` declaration on a `PaintQuad`, Discord's `host` as it came. An
/// element paints its background and its border as separate quads, the
/// border after its children, so a property changes only a quad that has
/// that part. A tint takes Discord's color, whatever rules wrote before it.
fn restyle(quad: &mut Quad, host: &Quad, prop: &Prop) {
   match prop {
      Prop::Background(_) if quad.filled() => {
         let background = quad.shape.background;
         quad.bytes[background..background + layout::BACKGROUND].fill(0);
         put(quad, prop);
      },
      Prop::BackgroundTint(color) => {
         let (background, solid) = (host.shape.background, host.shape.solid());
         let under = host.get(solid);
         if host.bytes[background..background + 4] == [0; 4] && under[3] > 0.0 {
            quad.set(solid, tint(under, *color));
         }
      },
      Prop::BorderColor(_) | Prop::Edge(Edges::BorderWidth, ..) if quad.bordered() => {
         put(quad, prop);
      },
      Prop::Edge(Edges::Radius, ..) => put(quad, prop),
      _ => {},
   }
}

#[cfg(test)]
mod tests {
   use phoenix_themes::{
      Color,
      ThemeSpec,
   };

   use super::*;
   use crate::elements::path::tests::stack;

   /// What was matched for the names on one stack is not kept for others.
   #[test]
   fn matching_follows_the_names() {
      let elements = ThemeSpec::parse_css("#a::box { background: #ffffff; }").elements();
      let named = stack(&[Some("a")]);
      let mut memo = Memo::default();
      matched(&mut memo, &elements.dark, 1, QUAD, Stack::new(&named));
      assert_eq!(memo.rules.len(), 1);
      matched(&mut memo, &elements.dark, 1, QUAD, Stack::new(&stack(&[Some("b")])));
      assert_eq!(memo.rules, Vec::<u32>::new());
   }

   fn quad(background: Floats, widths: Floats) -> Quad {
      // As `paints` reads it on 2498 and 2.0.100805.
      const SHAPE: QuadShape = QuadShape {
         background:    0x4,
         bounds:        0x4C,
         corner_radii:  0x5C,
         border_widths: 0x6C,
         border_color:  0x7C,
         bytes:         0x8C,
      };
      let mut quad = Quad::empty(&SHAPE);
      quad.set(quad.shape.solid(), background);
      quad.set(quad.shape.border_widths, widths);
      quad.set(quad.shape.corner_radii, [8.0; 4]);
      quad
   }

   #[test]
   fn a_box_changes_only_the_part_it_has() {
      let white = Prop::Background(Color::rgb(255, 255, 255));
      let tinted = Prop::BackgroundTint(Color::rgba(255, 0, 0, 128));
      let red = Prop::BorderColor(Color::rgb(255, 0, 0));
      let square = (0..4).map(|corner| Prop::Edge(Edges::Radius, corner, Len::Px(0.0)));
      let square = square.collect::<Vec<_>>();
      let mut background = quad([0.0, 0.0, 0.1, 1.0], [0.0; 4]);
      let mut border = quad([0.0; 4], [1.0; 4]);
      let host = quad([0.5, 0.5, 0.5, 0.5], [0.0; 4]);
      let mut tinted_background = host;
      let blue = Color::rgba(0, 0, 255, 64);
      for prop in [&tinted, &white, &Prop::BackgroundTint(blue)] {
         restyle(&mut tinted_background, &host, prop);
      }
      for quad in [&mut background, &mut border] {
         let host = *quad;
         for prop in [&tinted, &white, &red].into_iter().chain(&square) {
            restyle(quad, &host, prop);
         }
      }
      let shape = background.shape;
      let white = color_to_hsla(Color::rgb(255, 255, 255), None);
      assert_eq!(background.get(shape.solid()), white);
      let blue = color_to_hsla(blue, None);
      assert_eq!(tinted_background.get(shape.solid()), [blue[0], blue[1], blue[2], 0.5 * blue[3]]);
      assert_eq!(background.get(shape.border_color), [0.0; 4], "no border to color");
      assert_eq!(border.get(shape.solid()), [0.0; 4], "no background to fill");
      assert_eq!(border.get(shape.border_color), color_to_hsla(Color::rgb(255, 0, 0), None));
      assert_eq!(background.get(shape.corner_radii), [0.0; 4]);
      assert_eq!(border.get(shape.corner_radii), [0.0; 4]);
   }
}
