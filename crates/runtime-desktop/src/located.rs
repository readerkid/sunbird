//! What the locators found on this Discord build, kept in the Sunbird home so
//! the next start reuses it instead of reading the 500 MB binary again, which
//! is most of the time Sunbird adds to Discord's start.
//!
//! The saved results are keyed to the exact Discord file and to the locators'
//! own sources ([`phoenix_sigs::SOURCE`]), so an update to either reads the
//! binary again once. Addresses are saved with the image's base and moved to
//! the new one on load, since ASLR picks a fresh base each start.

use std::{
   fs,
   num::NonZero,
   ops::Deref,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
   thread,
};

use phoenix_hook::image::Image;
use phoenix_runtime::located::{
   rebase,
   save as write_cache,
   span,
};
#[cfg(x86_desktop)]
use phoenix_sigs::locate::profiles::{
   self,
   FriendRow,
   ProfileName,
};
use phoenix_sigs::{
   Found,
   index::{
      Index,
      Isa,
   },
   locate::{
      self,
      autocomplete::{
         self,
         Autocomplete,
      },
      build_expiry::{
         self,
         BuildExpiry,
      },
      call_idle::{
         self,
         GuildAfk,
      },
      channel::{
         self,
         ChannelSidebar,
      },
      chat::{
         self,
         DeleteCommand,
         PaneCommands,
      },
      commands::{
         self,
         BuiltinChoices,
         BuiltinCode,
         BuiltinLookup,
         BuiltinRun,
         BuiltinSections,
         BuiltinTable,
         Callee,
         OptionLayout,
      },
      counts::{
         self,
         PendingCounts,
      },
      dismiss_stack::{
         self,
         DismissStack,
      },
      favorite_media::{
         self,
         FavoriteMedia,
      },
      fields::{
         self,
         TextFields,
      },
      gif_menu::{
         self,
         GifItem,
         GifMenu,
      },
      gpui::{
         self,
         Gpui,
      },
      gpui_layout::{
         self,
         GpuiLayout,
      },
      mana_theme::{
         self,
         ManaTheme,
         SceneDraw,
      },
      media_viewer::{
         self,
         AvatarViewer,
      },
      menu::{
         self,
         MarkRead,
         MessageMenu,
         SubmenuLayout,
         TargetMenus,
      },
      message::{
         self,
         MessageRow,
      },
      modal::{
         self,
         Modal,
      },
      rail::{
         self,
         List,
      },
      rows::{
         self,
         DmRow,
      },
      scale_fade::{
         self,
         ScaleFade,
      },
      selectable::{
         self,
         Selectable,
      },
      server_tooltip::{
         self,
         Tooltip,
      },
      stream::{
         self,
         StreamQuality,
      },
      views::{
         self,
         Views,
      },
   },
};
use serde::{
   Deserialize,
   Serialize,
   de::DeserializeOwned,
};
use serde_json::{
   Map,
   Value,
};

const FILE: &str = "locators.json";

/// The index of Discord's code, built the first time a locator that reads it
/// runs: on a start with every result saved, never.
pub struct LazyIndex<'img> {
   image: &'img Image<'img>,
   index: OnceLock<Index<'img>>,
}

impl<'img> LazyIndex<'img> {
   pub const fn new(image: &'img Image<'img>) -> Self {
      Self {
         image,
         index: OnceLock::new(),
      }
   }

   /// [`phoenix_sigs::locate::hookable`] read from the image, so a warm start
   /// never builds the index for it.
   pub fn hookable(&self, func: usize) -> Found<String> {
      #[cfg(target_arch = "x86_64")]
      return locate::entry_moved(self.image, func)
         .map(|moved| format!("{func:#x} ({moved} bytes moved)"));
      #[cfg(not(target_arch = "x86_64"))]
      match self.image.function_bounds(func) {
         Some((start, end)) if start == func => {
            phoenix_sigs::locate::opening_hookable(self.image, func, end)
               .map(|()| format!("{func:#x}"))
         },
         // A leaf missing from the unwind table, which only the index lists.
         _ => phoenix_sigs::locate::hookable(self, func),
      }
   }
}

impl<'img> Deref for LazyIndex<'img> {
   type Target = Index<'img>;

   fn deref(&self) -> &Index<'img> {
      self.index.get_or_init(|| {
         let started = std::time::Instant::now();
         let index = Index::new(self.image, Isa::HOST);
         log::info!(
            "locators: indexed Discord's code in {:?}",
            started.elapsed()
         );
         index
      })
   }
}

/// A locator that its call sites and [`prefetch`] share, so both save one
/// result under one name.
pub struct Locator<T> {
   name:   &'static str,
   locate: fn(&LazyIndex<'_>) -> Found<T>,
}

impl<T: Serialize + DeserializeOwned> Locator<T> {
   const fn new(name: &'static str, locate: fn(&LazyIndex<'_>) -> Found<T>) -> Self {
      Self { name, locate }
   }

   /// [`get`] for this locator.
   pub fn get(&self, ix: &LazyIndex<'_>) -> Found<T> {
      get(self.name, || (self.locate)(ix))
   }
}

/// A [`Locator`] of any result.
trait Prefetch: Sync {
   fn name(&self) -> &'static str;
   fn run(&self, ix: &LazyIndex<'_>);
}

impl<T: Serialize + DeserializeOwned> Prefetch for Locator<T> {
   fn name(&self) -> &'static str {
      self.name
   }

   fn run(&self, ix: &LazyIndex<'_>) {
      let _ = self.get(ix);
   }
}

pub static ACCESS_GATE: Locator<usize> = Locator::new("locate::access_gate", |ix| {
   locate::access_gate(ix).map(|func| func.start)
});
pub static BUILD_DATE: Locator<String> =
   Locator::new("locate::build_date", |ix| locate::build_date(ix.image));
pub static BUILD_EXPIRY: Locator<Vec<BuildExpiry>> =
   Locator::new("build_expiry::state", |ix| build_expiry::state(ix));
pub static GPUI: Locator<Gpui> = Locator::new("locate::gpui::gpui", |ix| gpui::gpui(ix));
#[cfg(any(x86_desktop, arm64_desktop))]
pub static COMPOSER_INPUT: Locator<gpui::composer_input::ComposerInput> =
   Locator::new("gpui::composer_input", |ix| gpui::composer_input::locate(ix));
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static RICH_TEXT_FOCUS: Locator<gpui::composer_input::RichTextFocus> =
   Locator::new("gpui::composer_input::focus", |ix| gpui::composer_input::focus(ix));
pub static GPUI_LAYOUTS: Locator<GpuiLayout> = Locator::new("gpui_layout::gpui_layouts", |ix| {
   gpui_layout::gpui_layouts(ix, &GPUI.get(ix)?)
});
pub static MODAL: Locator<Modal> = Locator::new("modal::modal", |ix| {
   let layout = GPUI_LAYOUTS.get(ix)?;
   modal::modal(ix, GPUI.get(ix)?.div_into_any, &layout.div)
});
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static VIEW_NOTIFY: Locator<gpui::ViewNotify> =
   Locator::new("gpui::view_notify", |ix| gpui::view_notify(ix));
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static NEXT_FRAME: Locator<gpui::NextFrame> =
   Locator::new("gpui::next_frame", |ix| gpui::next_frame(ix));
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static APP_BORROW: Locator<gpui::AppBorrow> =
   Locator::new("gpui::app_borrow", |ix| gpui::app_borrow(ix));
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static GPUI_ACTIONS: Locator<locate::gpui_action::Actions> =
   Locator::new("gpui_action::actions", |ix| locate::gpui_action::actions(ix));
#[cfg(any(x86_desktop, target_os = "macos"))]
pub static KEYSTROKE_DISPATCH: Locator<gpui::KeystrokeDispatch> =
   Locator::new("gpui::keystroke_dispatch", |ix| gpui::keystroke_dispatch(ix));
#[cfg(all(target_os = "linux", x86_desktop))]
pub static LINUX_EVENT_LOOP: Locator<gpui::LinuxEventLoop> =
   Locator::new("gpui::linux_event_loop", |ix| gpui::linux_event_loop(ix));
pub static TEXT_FIELDS: Locator<TextFields> =
   Locator::new("fields::text_fields", |ix| fields::text_fields(ix));
pub static ANIMATION_FRAME: Locator<usize> =
   Locator::new("modal::animation_frame", |ix| modal::animation_frame(ix));
pub static MESSAGE_CONTEXT_MENU: Locator<MessageMenu> =
   Locator::new("menu::message_context_menu", |ix| {
      menu::message_context_menu(ix)
   });
pub static TARGET_MENUS: Locator<TargetMenus> = Locator::new("menu::target_menus", |ix| {
   // The `MenuItem` stride comes from the message menu's layout, which is
   // located and cached already.
   let item = MESSAGE_CONTEXT_MENU.get(ix)?.layout.size;
   menu::target_menus(ix, item)
});
pub static STATUS_MENU: Locator<usize> =
   Locator::new("menu::status_menu", |ix| menu::status_menu(ix));
#[cfg(x86_desktop)]
pub static SERVER_DROPDOWN: Locator<menu::ServerDropdown> =
   Locator::new("menu::server_dropdown", |ix| {
      let items = TARGET_MENUS
         .get(ix)?
         .guild?
         .items
         .ok_or("the server menu is made of message menu items")?;
      menu::server_dropdown(ix, items.new)
   });
pub static DM_ROW: Locator<DmRow> = Locator::new("rows::dm_row", |ix| rows::dm_row(ix));
#[cfg(x86_desktop)]
pub static PROFILE_NAME: Locator<ProfileName> = Locator::new("profiles::profile_name", |ix| {
   profiles::profile_name(ix, &GPUI_LAYOUTS.get(ix)?, &HEADER_TEXT.get(ix)?)
});
#[cfg(x86_desktop)]
pub static FRIEND_ROW: Locator<FriendRow> = Locator::new("profiles::friend_row", |ix| {
   profiles::friend_row(ix, &DM_ROW.get(ix)?, &GPUI_LAYOUTS.get(ix)?)
});
#[cfg(target_os = "linux")]
pub static PRIMARY_DISPLAY: Locator<locate::LinuxPrimaryDisplay> =
   Locator::new("locate::linux_primary_display", |ix| {
      locate::linux_primary_display(ix)
   });
#[cfg(target_os = "linux")]
pub static WAYLAND_FRAME: Locator<locate::WaylandFrame> =
   Locator::new("locate::wayland_frame", |ix| locate::wayland_frame(ix));
#[cfg(target_os = "linux")]
pub static X11_FRAME: Locator<locate::X11Frame> =
   Locator::new("locate::x11_frame", |ix| locate::x11_frame(ix));
pub static SUBMENU: Locator<SubmenuLayout> = Locator::new("menu::submenu", |ix| menu::submenu(ix));
pub static MANA_THEME: Locator<ManaTheme> =
   Locator::new("mana_theme::mana_theme", |ix| mana_theme::mana_theme(ix));
pub static ELEMENT_LAYOUT: Locator<locate::elements::ElementLayout> =
   Locator::new("elements::element_layout", |ix| locate::elements::element_layout(ix));
pub static ELEMENT_STYLES: Locator<locate::elements::ElementStyles> =
   Locator::new("elements::element_styles", |ix| {
      let layouts = GPUI_LAYOUTS.get(ix)?;
      // The names and arguments `gpui::locate_svg` and `locate_img` save these under.
      let svg = get("svg::svg_builders", || locate::svg::svg_builders(ix))?;
      let img = get("image::img_builders", || {
         locate::image::img_builders(ix, &layouts.div)
      })?;
      locate::elements::element_styles(ix, &GPUI.get(ix)?, &layouts, &svg, &img)
   });
pub static ELEMENT_NODES: Locator<locate::elements::NodeLayout> =
   Locator::new("elements::node_layout", |ix| locate::elements::node_layout(ix));
pub static ELEMENT_SVG: Locator<locate::svg::SvgLayout> = Locator::new("svg::svg_layout", |ix| {
   locate::svg::svg_layout(
      ix,
      &get("svg::svg_builders", || locate::svg::svg_builders(ix))?,
   )
});
pub static ELEMENT_PAINTS: Locator<locate::paint::Paints> =
   Locator::new("paint::paints", |ix| locate::paint::paints(ix));
pub static EFFECT_LAYERS: Locator<locate::effects::Effects> =
   Locator::new("effects::effects", |ix| {
      let paints = ELEMENT_PAINTS.get(ix)?;
      locate::effects::effects(ix, &paints)
   });
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static PICTURE: Locator<locate::paint::Picture> = Locator::new("paint::picture", |ix| {
   locate::paint::picture(ix, ELEMENT_PAINTS.get(ix)?.image)
});
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static MOUSE_INPUT: Locator<locate::mouse_input::MouseInput> =
   Locator::new("mouse_input::mouse_input", |ix| {
      let found = KEYSTROKE_DISPATCH.get(ix)?;
      locate::mouse_input::mouse_input(ix, found.dispatch, found.key_down.tag)
   });
pub static SCENE_DRAW: Locator<SceneDraw> =
   Locator::new("mana_theme::scene_draw", |ix| mana_theme::scene_draw(ix));
#[cfg(all(windows, x86_desktop))]
pub static PICTURE_DRAW: Locator<locate::picture_draw::PictureDraw> =
   Locator::new("picture_draw::picture_draw", |ix| {
      locate::picture_draw::picture_draw(ix, &SCENE_DRAW.get(ix)?)
   });
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static WINDOW_FRAMES: Locator<phoenix_sigs::locate::frames::WindowFrames> =
   Locator::new("frames::window_frames", |ix| {
      phoenix_sigs::locate::frames::window_frames(ix)
   });
pub static MARK_READ: Locator<MarkRead> = Locator::new("menu::mark_read", |ix| menu::mark_read(ix));
pub static VOICE_CONTROLS: Locator<locate::voice_controls::VoiceControls> =
   Locator::new("voice_controls::voice_controls", |ix| {
      locate::voice_controls::voice_controls(ix)
   });
#[cfg(all(windows, x86_desktop))]
pub static GO_LIVE_CONTROLS: Locator<locate::stream_source::StreamControls> =
   Locator::new("stream_source::controls", |ix| locate::stream_source::controls(ix));
pub static USER_SETTINGS_SET: Locator<usize> =
   Locator::new("settings::user_settings_set", |ix| {
      phoenix_sigs::locate::settings::user_settings_set(ix)
   });
pub static BUILTIN_TABLE: Locator<BuiltinTable> =
   Locator::new("commands::builtin_table", |ix| commands::builtin_table(ix));
pub static BUILTIN_CODE: Locator<BuiltinCode> = Locator::new("commands::builtin_code", |ix| {
   commands::builtin_code(ix, &BUILTIN_TABLE.get(ix)?)
});
pub static SUBMIT: Locator<Callee> = Locator::new("commands::submit", |ix| commands::submit(ix));
pub static BUILTIN_RUN: Locator<BuiltinRun> = Locator::new("commands::builtin_run", |ix| {
   commands::builtin_run(ix, &BUILTIN_CODE.get(ix)?)
});
pub static BUILTIN_LOOKUP: Locator<BuiltinLookup> =
   Locator::new("commands::builtin_lookup", |ix| {
      commands::builtin_lookup(
         ix,
         &BUILTIN_TABLE.get(ix)?,
         &BUILTIN_RUN.get(ix)?,
         SUBMIT.get(ix)?,
      )
   });
pub static BUILTIN_ANALYTICS: Locator<Callee> = Locator::new("commands::builtin_analytics", |ix| {
   commands::builtin_analytics(ix, &BUILTIN_LOOKUP.get(ix)?)
});
pub static BUILTIN_CHOICES: Locator<BuiltinChoices> =
   Locator::new("commands::builtin_choices", |ix| {
      commands::builtin_choices(ix, &BUILTIN_CODE.get(ix)?)
   });
pub static BUILTIN_OPTIONS: Locator<OptionLayout> =
   Locator::new("commands::builtin_option_layout", |ix| {
      commands::builtin_option_layout(ix, &BUILTIN_CHOICES.get(ix)?)
   });
pub static BUILTIN_SECTIONS: Locator<BuiltinSections> =
   Locator::new("commands::builtin_sections", |ix| {
      commands::builtin_sections(ix, &BUILTIN_TABLE.get(ix)?, &BUILTIN_CODE.get(ix)?)
   });
pub static GUILD_AFK: Locator<GuildAfk> =
   Locator::new("call_idle::guild_afk", |ix| call_idle::guild_afk(ix));
pub static VIEWS: Locator<Views> = Locator::new("views::views", |ix| views::views(ix));
pub static DELETE_COMMAND: Locator<DeleteCommand> =
   Locator::new("chat::delete_command", |ix| chat::delete_command(ix));
pub static PANE_COMMANDS: Locator<PaneCommands> =
   Locator::new("chat::pane_commands", |ix| chat::pane_commands(ix));
pub static AVATAR_VIEWER: Locator<AvatarViewer> =
   Locator::new("media_viewer::avatar_viewer", |ix| {
      media_viewer::avatar_viewer(ix)
   });
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static HIDDEN_CURSOR: Locator<u8> =
   Locator::new("media_viewer::hidden_cursor", |ix| media_viewer::hidden_cursor(ix));
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static VIEWER_OPENER: Locator<media_viewer::Opener> =
   Locator::new("media_viewer::opener", |ix| {
      media_viewer::opener(ix, &AVATAR_VIEWER.get(ix)?)
   });
#[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
pub static VIEWER_ZOOM: Locator<usize> =
   Locator::new("media_viewer::set_zoom", |ix| media_viewer::set_zoom(ix));
pub static FAVORITE_MEDIA: Locator<FavoriteMedia> =
   Locator::new("favorite_media::favorite_media", |ix| {
      favorite_media::favorite_media(ix)
   });
pub static GIF_MENU: Locator<GifMenu> =
   Locator::new("gif_menu::gif_menu", |ix| gif_menu::gif_menu(ix));
pub static GIF_ITEM: Locator<GifItem> =
   Locator::new("gif_menu::gif_item", |ix| gif_menu::gif_item(ix));
pub static AUTOCOMPLETE: Locator<Autocomplete> =
   Locator::new("autocomplete::autocomplete", |ix| autocomplete::autocomplete(ix));
pub static PENDING_COUNTS: Locator<PendingCounts> =
   Locator::new("counts::pending_counts", |ix| counts::pending_counts(ix));
pub static UNREAD_BADGE: Locator<locate::CodePatch> =
   Locator::new("badge::unread_badge", |ix| {
      phoenix_sigs::locate::badge::unread_badge(ix)
   });
pub static SELECTABLE: Locator<Selectable> =
   Locator::new("selectable::selectable", |ix| selectable::selectable(ix));
pub static SELECTION_COPY: Locator<usize> =
   Locator::new("selectable::copy_selection", |ix| selectable::copy_selection(ix));
pub static RAIL_LIST: Locator<List> = Locator::new("rail::list", |ix| rail::list(ix));
pub static RAIL_ITEM: Locator<usize> = Locator::new("rail::item", |ix| rail::item(ix));
pub static RAIL_FOLDERS: Locator<rail::Folders> =
   Locator::new("rail::folders", |ix| rail::folders(ix));
pub static FOLDER_TRANSITION: Locator<usize> =
   Locator::new("rail::folder_transition", |ix| rail::folder_transition(ix));
pub static FOLDER_AREA: Locator<rail::FolderArea> =
   Locator::new("rail::folder_area", |ix| rail::folder_area(ix));
pub static RAIL_TOOLTIPS: Locator<Vec<rail::Tooltip>> =
   Locator::new("rail::tooltips", |ix| rail::tooltips(ix));
pub static RAIL_BOXES: Locator<channel::RailBoxes> = Locator::new("channel::rail_boxes", |ix| {
   channel::rail_boxes(ix, &CHANNEL_SIDEBAR.get(ix)?)
});
pub static PUBLISHED_COLUMN: Locator<channel::PublishedColumn> =
   Locator::new("channel::published_column", |ix| {
      channel::published_column(ix, &CHANNEL_SIDEBAR.get(ix)?)
   });
pub static DISMISS_STACK: Locator<DismissStack> =
   Locator::new("dismiss_stack::dismiss_stack", |ix| {
      dismiss_stack::dismiss_stack(ix)
   });
pub static CHANNEL_SIDEBAR: Locator<ChannelSidebar> =
   Locator::new("channel::channel_sidebar", |ix| {
      channel::channel_sidebar(ix)
   });
pub static STREAM_QUALITY: Locator<StreamQuality> =
   Locator::new("stream::stream_quality", |ix| stream::stream_quality(ix));
pub static SERVER_TOOLTIP: Locator<Tooltip> =
   Locator::new("server_tooltip::tooltip", |ix| server_tooltip::tooltip(ix));
pub static HEADER: Locator<locate::header::MessageHeader> =
   Locator::new("header::message_header", |ix| locate::header::message_header(ix));
/// Read before the arm64 header hooks rewrite `child_node` and the producer.
#[cfg(x86_desktop)]
pub static MESSAGE_TOOLBAR: Locator<locate::message_toolbar::MessageToolbar> =
   Locator::new("message_toolbar", |ix| {
      locate::message_toolbar::message_toolbar(ix, HEADER.get(ix)?.child_node)
   });
#[cfg(x86_desktop)]
pub static FOLDS: Locator<locate::folds::Folds> =
   Locator::new("folds", |ix| locate::folds::folds(ix));
pub static NODE_STYLE: Locator<usize> = Locator::new("header::node_style", |ix| {
   locate::header::node_style(
      ix,
      &HEADER_TEXT.get(ix)?,
      GPUI_LAYOUTS.get(ix)?.style.text_color,
   )
});
pub static HEADER_TEXT: Locator<locate::header::NodeText> =
   Locator::new("header::node_text", |ix| {
      locate::header::node_text(ix, &HEADER.get(ix)?)
   });
#[cfg(x86_desktop)]
pub static NAME_STYLE: Locator<locate::header::NameStyle> =
   Locator::new("header::name_style", |ix| {
      locate::header::name_style(ix, &HEADER.get(ix)?)
   });
pub static MESSAGE_ROW: Locator<MessageRow> =
   Locator::new("message::message_row", |ix| message::message_row(ix));
pub static SCALE_FADE: Locator<ScaleFade> =
   Locator::new("scale_fade::scale_fade", |ix| scale_fade::scale_fade(ix));
pub static FOLDER_GRID: Locator<locate::folder_icon::FolderGrid> =
   Locator::new("folder_icon::folder_grid", |ix| {
      let div = GPUI_LAYOUTS.get(ix)?.div;
      // The name and arguments `gpui::locate_img` saves this under.
      let img = get("image::img_builders", || {
         locate::image::img_builders(ix, &div)
      })?;
      locate::folder_icon::folder_grid(ix, img.new)
   });
pub static FOLDER_OPEN: Locator<locate::folder_icon::OpenTile> =
   Locator::new("folder_icon::open_tile", |ix| {
      locate::folder_icon::open_tile(ix, FOLDER_GRID.get(ix)?.grid)
   });
pub static GUILD_ICON: Locator<locate::guild_icon::GuildIcon> =
   Locator::new("guild_icon::guild_icon", |ix| locate::guild_icon::guild_icon(ix));
pub static FOLDER_TOGGLE: Locator<locate::folder_toggle::FolderToggle> =
   Locator::new("folder_toggle::folder_toggle", |ix| {
      locate::folder_toggle::folder_toggle(ix)
   });
pub static SELECTED_SERVER: Locator<locate::folder_toggle::Selected> =
   Locator::new("folder_toggle::selected", |ix| locate::folder_toggle::selected(ix));
pub static FOLDER_HOVER: Locator<usize> = Locator::new("folder_icon::tile_hover", |ix| {
   let grid = FOLDER_GRID.get(ix)?;
   let wrap = grid.wrap.ok_or("no plain wrap")?;
   locate::folder_icon::tile_hover(ix, FOLDER_OPEN.get(ix)?.tile, wrap, grid.mask_size)
});
pub static DM_LIST: Locator<locate::dm_list::DmList> =
   Locator::new("dm_list::dm_list", |ix| locate::dm_list::dm_list(ix));
pub static DM_KEYBIND_RETURN: Locator<usize> = Locator::new("dm_list::keybind_return", |ix| {
   locate::dm_list::keybind_return(ix, DM_LIST.get(ix)?.private_channel_ids)
});

/// Runs the slowest locators this build has no saved result for on every
/// core, before any hook changes the code they read, so their call sites find
/// them saved. Run serially they took most of a 3.3 s cold start on Linux.
/// The ones reading only the image follow the access gate, which builds the
/// index, so they run while it builds.
#[expect(clippy::too_many_lines, reason = "one line per prefetched locator")]
pub fn prefetch(ix: &LazyIndex<'_>) {
   let locators: &[&dyn Prefetch] = &[
      &ACCESS_GATE,
      #[cfg(any(x86_desktop, arm64_desktop))]
      &COMPOSER_INPUT,
      &TEXT_FIELDS,
      &ANIMATION_FRAME,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &VIEW_NOTIFY,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &NEXT_FRAME,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &APP_BORROW,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &KEYSTROKE_DISPATCH,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &GPUI_ACTIONS,
      #[cfg(all(target_os = "linux", x86_desktop))]
      &LINUX_EVENT_LOOP,
      &MESSAGE_CONTEXT_MENU,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &MOUSE_INPUT,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &VIEWER_OPENER,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &VIEWER_ZOOM,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &HIDDEN_CURSOR,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &PICTURE,
      &TARGET_MENUS,
      &STATUS_MENU,
      #[cfg(x86_desktop)]
      &SERVER_DROPDOWN,
      &DM_ROW,
      #[cfg(x86_desktop)]
      &PROFILE_NAME,
      #[cfg(x86_desktop)]
      &FRIEND_ROW,
      &MODAL,
      #[cfg(target_os = "linux")]
      &PRIMARY_DISPLAY,
      #[cfg(target_os = "linux")]
      &WAYLAND_FRAME,
      #[cfg(target_os = "linux")]
      &X11_FRAME,
      &SUBMENU,
      &BUILD_EXPIRY,
      &MANA_THEME,
      &MARK_READ,
      &VOICE_CONTROLS,
      #[cfg(all(windows, x86_desktop))]
      &GO_LIVE_CONTROLS,
      &BUILTIN_TABLE,
      &BUILTIN_CODE,
      &SUBMIT,
      &BUILTIN_RUN,
      &BUILTIN_LOOKUP,
      &BUILTIN_ANALYTICS,
      &BUILTIN_CHOICES,
      &BUILTIN_OPTIONS,
      &BUILTIN_SECTIONS,
      &GUILD_AFK,
      &VIEWS,
      &DELETE_COMMAND,
      &PANE_COMMANDS,
      &SCENE_DRAW,
      &EFFECT_LAYERS,
      #[cfg(all(windows, x86_desktop))]
      &PICTURE_DRAW,
      #[cfg(all(x86_desktop, any(windows, target_os = "linux")))]
      &WINDOW_FRAMES,
      &AVATAR_VIEWER,
      &FAVORITE_MEDIA,
      #[cfg(x86_desktop)]
      &GIF_MENU,
      #[cfg(x86_desktop)]
      &GIF_ITEM,
      #[cfg(x86_desktop)]
      &AUTOCOMPLETE,
      &PENDING_COUNTS,
      &UNREAD_BADGE,
      &SELECTABLE,
      &SELECTION_COPY,
      &RAIL_ITEM,
      &RAIL_FOLDERS,
      &DISMISS_STACK,
      &CHANNEL_SIDEBAR,
      &STREAM_QUALITY,
      &SERVER_TOOLTIP,
      #[cfg(x86_desktop)]
      &MESSAGE_ROW,
      #[cfg(any(x86_desktop, target_os = "macos"))]
      &NODE_STYLE,
      &HEADER_TEXT,
      #[cfg(x86_desktop)]
      &NAME_STYLE,
      // Reads the server list entry's body, which `server_list` hooks.
      &FOLDER_GRID,
      &FOLDER_OPEN,
      &FOLDER_TOGGLE,
      &GUILD_ICON,
      &SELECTED_SERVER,
      &FOLDER_HOVER,
      &DM_LIST,
      &DM_KEYBIND_RETURN,
   ];
   let missing = cache().as_ref().map(|cache| {
      locators
         .iter()
         .filter(|locator| !cache.saved.results.contains_key(locator.name()))
         .collect::<Vec<_>>()
   });
   let Some(missing) = missing else {
      return;
   };
   let next = AtomicUsize::new(0);
   let workers = thread::available_parallelism()
      .map_or(1, NonZero::get)
      .min(missing.len());
   thread::scope(|scope| {
      for _ in 0..workers {
         scope.spawn(|| {
            while let Some(locator) = missing.get(next.fetch_add(1, Ordering::Relaxed)) {
               locator.run(ix);
            }
         });
      }
   });
}

/// The saved results, as `locators.json` holds them.
#[derive(Serialize, Deserialize)]
struct Saved {
   key:     String,
   /// The image's address range the addresses were found in.
   base:    u64,
   end:     u64,
   results: Map<String, Value>,
}

struct Cache {
   path:    PathBuf,
   saved:   Saved,
   changed: bool,
   reused:  usize,
   found:   usize,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn cache() -> std::sync::MutexGuard<'static, Option<Cache>> {
   CACHE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Loads what was saved for `image` from `home`, moved to its base.
pub fn load(image: &Image<'_>, home: &Path) {
   let Some((base, end)) = span(image) else {
      return;
   };
   let key = key(image);
   let path = home.join(FILE);
   let results = fs::read(&path)
      .ok()
      .and_then(|bytes| serde_json::from_slice::<Saved>(&bytes).ok())
      .filter(|saved| saved.key == key)
      .map_or_else(Map::new, |mut saved| {
         let moved = base.wrapping_sub(saved.base);
         if moved != 0 {
            for value in saved.results.values_mut() {
               rebase(value, saved.base..saved.end, moved);
            }
         }
         saved.results
      });
   *cache() = Some(Cache {
      path,
      saved: Saved {
         key,
         base,
         end,
         results,
      },
      changed: false,
      reused: 0,
      found: 0,
   });
}

/// What `locate` finds, saved under `name`: the saved result when there is
/// one for this build, else `locate`'s, which is saved for the next start.
/// A miss is saved too, so a locator this build does not match is not run
/// again either.
pub fn get<T: Serialize + DeserializeOwned>(
   name: &'static str,
   locate: impl FnOnce() -> Found<T>,
) -> Found<T> {
   let saved = cache()
      .as_ref()
      .and_then(|cache| cache.saved.results.get(name).cloned());
   if let Some(saved) = saved
      && let Ok(found) = serde_json::from_value::<Result<T, String>>(saved)
   {
      if let Some(cache) = cache().as_mut() {
         cache.reused += 1;
      }
      return found;
   }
   let found = locate();
   if let Some(cache) = cache().as_mut()
      && let Ok(value) = serde_json::to_value(&found)
   {
      cache.saved.results.insert(name.to_owned(), value);
      cache.changed = true;
      cache.found += 1;
   }
   found
}

/// Writes what changed for the next start, and logs how many results were
/// reused.
pub fn save() {
   let Some(cache) = cache().take() else {
      return;
   };
   log::info!(
      "locators: {} reused, {} found on this build",
      cache.reused,
      cache.found
   );
   if !cache.changed {
      return;
   }
   if let Err(err) = write_cache(&cache.path, &cache.saved) {
      log::warn!("locators: could not save {}: {err}", cache.path.display());
   }
}

/// This Discord file and these locators: the file's size and modification
/// time, its unwind table or build ID, and the locators' source hash.
fn key(image: &Image<'_>) -> String {
   let file = fs::metadata(&image.path).ok();
   let size = file.as_ref().map_or(0, fs::Metadata::len);
   let modified = file
      .and_then(|file| file.modified().ok())
      .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
      .map_or(0, |time| time.as_nanos());
   let build = image.build_id.as_ref().map_or_else(
      || {
         // PE images have no build ID; their unwind table changes with every
         // build.
         image
            .pdata
            .and_then(|pdata| image.read(pdata.addr, pdata.len))
            .map_or(0, fnv)
      },
      |id| fnv(id.as_bytes()),
   );
   format!("{}:{size}:{modified}:{build}", phoenix_sigs::SOURCE)
}

fn fnv(bytes: &[u8]) -> u64 {
   bytes.iter().fold(0xCBF2_9CE4_8422_2325, |hash, &byte| {
      (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
   })
}
