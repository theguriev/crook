//! [`Workspace`]: the state behind the window, and the one place it changes.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

/// How often the themes folder is re-read while the Themes panel is open.
///
/// Fast enough that saving a theme file and looking at the window feels
/// immediate, slow enough that a folder of fifty themes is a directory walk
/// somebody would have to go looking for in a profiler. It costs nothing at
/// all while the panel is closed — see [`Workspace::watch_themes`].
pub(super) const THEMES_POLL: Duration = Duration::from_millis(750);

/// How often `keybindings.json` is re-read while the settings are showing.
///
/// A stat and a small parse, on the background pool, at a cadence a person
/// saving a file and turning back to the window does not notice — the same
/// arrangement the themes folder has, for the same reason.
pub(super) const KEYBINDINGS_POLL: Duration = THEMES_POLL;

/// How often `settings.json` is looked at for what other windows, the command
/// line and a person's editor changed in it.
///
/// For as long as the window is open, unlike the two above: what this
/// carries includes a plugin's grant, and a revoke made elsewhere has to
/// reach a plugin running here without anybody opening a page. One small
/// file read on a thread of its own, and the window woken only when it says
/// something new — see [`crate::settings::watch`].
pub(super) const SETTINGS_POLL: Duration = THEMES_POLL;

/// How long a settings save that found another Crook holding the lock waits
/// before it tries again. See [`crate::settings::LockBusy`].
pub(super) const SETTINGS_SAVE_RETRY: Duration = Duration::from_millis(500);

/// How long a list sorted by activity waits, once the pointer has left a row
/// or a sort came due under a row being carried, before it looks again and
/// sorts.
///
/// Longer than a pointer takes to cross the gap between two rows, which
/// reports a leave too, and short enough that a tab with news is on top by
/// the time an eye that left the list comes back to it.
const SORT_SETTLE: Duration = Duration::from_millis(300);

use crook_plugin_api::Event;
use crook_terminal::{BlockId, Rows, Snapshot};
use crookui_core::elements::{MouseStateHandle, ScrollStateHandle};
use crookui_core::event::Keystroke;
use crookui_core::fonts::FamilyId;
use crookui_core::geometry::{RectF, vec2f};
use crookui_core::prelude::*;

use crate::clipboard::Clipboard;
use crate::control::ask::{Asks, Cause, How};
use crate::control::watch::{self, Watches};
use crate::editor::Selection;
use crate::file_drop;
use crate::git::GitFacts;
use crate::git_model::GitModel;
use crate::input_keys::{Binding, Intent, Platform};
use crate::keybindings::{Context, Keybindings, PendingSave, Recording, Resolution};
use crate::notify::{Cooldown, LONG_COMMAND, Notice, Notifier, Occasion, Silent};
use crate::pane_blocks::{PAGE_OVERLAP, PaneBlocks, ScrollCause};
use crate::pane_composition::PaneComposition;
use crate::pane_find::{Matches, PaneFind};
use crate::pane_link::{self, Found, Opens, PaneLink};
use crate::pane_selection::PaneSelection;
use crate::pane_split::DividerDrag;
use crate::pane_surface::{self, Surface};
use crate::platform_insets::{ControlLayout, LayoutInsets, WindowChrome};
use crate::plugin::{ActionId, ActionName, Host, PageId, PluginId, SectionId, Watch};
use crate::plugins::settings::SETTINGS_SECTION;
use crate::plugins::store::index::{self, Heard, Release};
use crate::selection::{Blocks, Cells, Filter};
use crate::settings::watch::{OnDisk, Seen, Watch as SettingsWatch, after, on_a_thread};
use crate::settings::{
    Changes, DEFAULT_FONT_SIZE, Density, FONT_SIZE_STEP, GeneralOptions, Granularity, Settings,
    TabOptions,
};
use crate::shell_integration::Standing;
use crate::tab::{
    AgentSession, AgentStatus, Asking, Attention, Direction, GroupId, Pane, PaneId, PullRequest,
    PullRequestCheck, StatusSource, Tab, TabAction, TabEffect, TabGroup, TabId, TabStrip,
    TitleSays,
};
use crate::terminal_font::CellFont;
use crate::terminal_model::{
    BlockHistory, BracketedPaste, Endings, TerminalHandle, TerminalModel, TerminalUpdate,
};
use crate::text_input::{CARET_PHASE, TextInput};
use crate::theme::creator::Draft;
use crate::theme::{Available, theme};
use crate::window_controls::WindowHandle;
use crate::{Channel, WINDOW_CHROME};

use super::action::{
    AskAction, BlockAction, BlockEdge, BlockPart, ChangesAction, CrashNoteAction, CreatorField,
    EndingAction, FindAction, OptionsAction, SearchAction, SettingsAction, Subject, TabMenuAction,
    ThemeAction, WindowAction, WorkspaceAction, WorktreeAction,
};
use super::answer_list::{self, AskList};
use super::answering::{self, AskCard, Withdrawn};
use super::block_list::block_text;
use super::changes_panel::{ChangesPanelState, Editor, HunkRead};
use super::closed::{Closed, Taking};
use super::closing::{self, Close, Question};
use super::connecting::{self, Connections};
use super::crash_note::CrashNote;
use super::finish::{Again, Finishing};
use super::header_chip::HeaderChip;
use super::held_locks::HeldLocks;
use super::row_content::row_name;
use super::session_note::SessionNote;
use super::settings_page::focus::{Key as SettingsKey, Place};
use super::settings_page::{self, SettingsState};
use super::tab_context_menu::TabContextMenuState;
use super::tab_menu::{
    Contents, Going, Looked, Mode as WorktreeMode, Pruning, Sweep, TabMenuState,
};
use super::tabs_panel::drag::{Carried, PanelDrag};
use super::tabs_panel::edge::PanelResize;
use super::tabs_panel::geometry::RowGeometry;
use super::tabs_panel::search::SearchState;
use super::theme_panel::{Mode, ThemePanelState};
use super::tooltip::{Named, Tip, TipKey, Tips};
use super::{body, crash_note, header_toolbar, session_note, tabs_panel};
use crate::agent::connect::Step;

/// How far into a panel row `--carry` presses.
///
/// Left of centre: inside the row whatever the density, and clear of the close
/// button reserved at its trailing edge, which would answer the press itself.
const PANEL_GRIP_X: f32 = 40.;

/// And how far into a block, measured from its top edge — a point inside the
/// heading, which is the part of a block that is not one of its rows.
const PANEL_HEADING_GRIP: f32 = 8.;

/// The two font families the interface is set in, resolved once at startup.
///
/// Passed down rather than looked up, because resolving a family is a search
/// through the system font database and a view renders many times a second.
#[derive(Copy, Clone)]
pub struct Fonts {
    /// Labels, buttons, the chip.
    pub ui: FamilyId,
    /// Anything that stands in for terminal output.
    pub monospace: FamilyId,
}

/// What the workspace calls when the last tab is closed.
///
/// A callback rather than a window handle, so nothing in this module names the
/// windowing layer: the headless snapshot path passes a no-op and gets the
/// same code path a real window gets.
pub type QuitRequest = Rc<dyn Fn()>;

/// What the mouse is doing to one pane, kept across renders.
///
/// The element tree is thrown away every time the view re-renders, so hover
/// and press state cannot live in it. It lives here, keyed by identity, and is
/// handed back to the elements each frame.
///
/// Keyed by [`PaneId`] and not [`TabId`], because in `Panes` view one tab
/// draws several chips: sharing one entry between them would light them all up
/// together, and the close-button guard in the chip's click handler would
/// swallow clicks meant for a sibling.
pub(super) struct PaneInteraction {
    /// The pane's chip in the bar.
    pub(super) chip: MouseStateHandle,
    /// That chip's close button.
    pub(super) close: MouseStateHandle,
    /// The pull request chip on the pane's row, which is a link.
    pub(super) pull_request: MouseStateHandle,
    /// The pane's panel in the body.
    pub(super) body: MouseStateHandle,
    /// The selection gesture in the pane's output. See [`PaneSelection`].
    pub(super) selection: PaneSelection,
    /// The find bar over the pane's output. See [`PaneFind`].
    pub(super) find: PaneFind,
    /// The link under the pointer in the pane's output. See [`PaneLink`].
    pub(super) links: PaneLink,
    /// Where the pane's block list is scrolled to and what the pointer is
    /// over. See [`PaneBlocks`].
    pub(super) blocks: PaneBlocks,
    /// What an input method is composing into the program in the pane, while
    /// the program has the keyboard. See [`PaneComposition`].
    pub(super) composition: PaneComposition,
}

/// What the mouse is doing to one tab's chrome in the panel.
///
/// Tab-level rather than pane-level: in `Panes` granularity one tab draws
/// several rows, and the container lifts while the pointer is over any of
/// them. One entry for several rows, not one per row.
#[derive(Default)]
pub(super) struct TabInteraction {
    /// The box around all of the tab's rows.
    pub(super) container: MouseStateHandle,
    /// The tab's name above them, which only a split tab draws.
    pub(super) header: MouseStateHandle,
}

/// What the mouse is doing to one group's chrome in the panel.
///
/// Keyed by [`GroupId`] and separate from [`TabInteraction`] for the reason
/// that one is separate from a row's: a group's heading lifts, and its close
/// button lights, while the pointer is over the *group* — which is one piece
/// of state for however many tabs are folded under it.
#[derive(Default)]
pub(super) struct GroupInteraction {
    /// The box around the heading and its members.
    pub(super) container: MouseStateHandle,
    /// The heading itself, which folds the group away and is what a drag
    /// picks the whole block up by.
    pub(super) heading: MouseStateHandle,
    /// The cross at its right, which closes every tab in the group.
    pub(super) close: MouseStateHandle,
}

/// The options menu: whether it is up, and what the mouse is doing to each of
/// its controls.
///
/// One handle per control and never a shared one. Warp learned this the hard
/// way: it used to render the popup in two element trees, and because both
/// copies read the same handle, the first copy's mouse-up took the click count
/// and left `None` for the second — every click on every item silently
/// dropped. Crook's `Hoverable` takes the count the same way, so the bug ports
/// over exactly. One tree, one handle per row.
#[derive(Default)]
pub(super) struct MenuState {
    /// Whether the popup is up.
    pub(super) open: bool,
    /// "View as: Panes".
    pub(super) panes: MouseStateHandle,
    /// "View as: Tabs".
    pub(super) tabs: MouseStateHandle,
    /// "Density: Compact".
    pub(super) compact: MouseStateHandle,
    /// "Density: Expanded".
    pub(super) expanded: MouseStateHandle,
    /// "Pane title as: Command / Conversation".
    pub(super) primary_command: MouseStateHandle,
    /// "Pane title as: Working Directory".
    pub(super) primary_directory: MouseStateHandle,
    /// "Pane title as: Branch".
    pub(super) primary_branch: MouseStateHandle,
    /// The first "Additional metadata" row, whichever value it holds.
    pub(super) subtitle_first: MouseStateHandle,
    /// The second "Additional metadata" row.
    pub(super) subtitle_second: MouseStateHandle,
    /// "Show: PR link".
    pub(super) pr_link: MouseStateHandle,
    /// The info dot on "Show: PR link".
    pub(super) pr_link_info: MouseStateHandle,
    /// "Show: Diff stats".
    pub(super) diff_stats: MouseStateHandle,
    /// "Show details on hover".
    pub(super) details_on_hover: MouseStateHandle,
    /// "Show tab numbers".
    pub(super) tab_numbers: MouseStateHandle,
    /// "Sort by recent activity".
    pub(super) sort_by_activity: MouseStateHandle,
    /// The row that opens the settings page.
    pub(super) settings: MouseStateHandle,
    /// How far the rows are scrolled, in a window too short for them all.
    pub(super) scroll: ScrollStateHandle,
}

impl MenuState {
    /// Drops every hover and press the popup was holding.
    ///
    /// Called when something other than a press on the list's own ground takes
    /// the menu down — today, the settings page opening over it. Every row is about to
    /// stop existing without seeing a hover-out, and the next time the menu
    /// opens the row the pointer happened to be on would come back lit.
    ///
    /// Written out one handle at a time, like the struct itself, because the
    /// fields are what stops two controls from sharing one state; a loop here
    /// would need a collection, and a collection is the thing this type exists
    /// not to be.
    fn forget_hover_state(&self) {
        for state in [
            &self.panes,
            &self.tabs,
            &self.compact,
            &self.expanded,
            &self.primary_command,
            &self.primary_directory,
            &self.primary_branch,
            &self.subtitle_first,
            &self.subtitle_second,
            &self.pr_link,
            &self.pr_link_info,
            &self.diff_stats,
            &self.details_on_hover,
            &self.tab_numbers,
            &self.sort_by_activity,
            &self.settings,
        ] {
            state.lock().reset_interaction_state();
        }
    }
}

/// The menu a block opens: which block it is up on, what could be read about
/// that block when it opened, and what the mouse is doing to each of its rows.
///
/// One handle per row and never a shared one, for the reason
/// [`MenuState`] gives.
///
/// **The two facts are read once, when the menu opens.** The branch is a file
/// on disk and the block's own facts are behind a lock the terminal thread
/// holds; a menu that asked for either on every frame it is drawn would be
/// asking sixty times a second for an answer that cannot change while a modal
/// underlay is over the window. It is the same reason the worktree menu reads
/// its repository once.
#[derive(Default)]
pub struct BlockMenuState {
    /// Whose list the menu is up on, and which block of it.
    pub(super) on: Option<(PaneId, BlockId)>,
    /// How far the entries are scrolled, in a window too short for them all.
    pub(super) scroll: ScrollStateHandle,
    /// The branch the block's directory was on when the menu opened, when it
    /// was in a repository at all.
    pub(crate) branch: Option<String>,
    /// Whether the block reported where its own output starts, which is what
    /// says the "Copy output" row can do anything.
    pub(super) output_from: Option<usize>,
    /// Where the shell was when the block opened.
    pub(crate) directory: Option<PathBuf>,
    /// Whether that directory is on another machine: the block ran on the
    /// far side of an `ssh`, and its shell said so. The path is still copied
    /// as the shell said it, and nothing on this machine is read by it — not
    /// the branch, and not a plugin's place.
    pub(crate) elsewhere: bool,
    /// The command line the block ran, when it has one.
    pub(crate) command: Option<String>,
    /// The status the shell reported for it, when it reported one.
    ///
    /// Nothing in Crook's own entries draws this. It is here because a
    /// plugin's may: "report this failure" is an entry that has no business
    /// being offered on a command that succeeded.
    pub(crate) exit: Option<i32>,
    /// "Copy".
    pub(super) copy: MouseStateHandle,
    /// "Copy command".
    pub(super) copy_command: MouseStateHandle,
    /// "Copy output".
    pub(super) copy_output: MouseStateHandle,
    /// "Copy working directory".
    pub(super) copy_directory: MouseStateHandle,
    /// "Copy git branch".
    pub(super) copy_branch: MouseStateHandle,
    /// "Scroll to top of block".
    pub(super) scroll_top: MouseStateHandle,
    /// "Scroll to bottom of block".
    pub(super) scroll_bottom: MouseStateHandle,
    /// "Run again".
    pub(super) rerun: MouseStateHandle,
    /// Whether the block was bookmarked when the menu opened, which is what
    /// the row says it will do.
    pub(super) bookmarked: bool,
    /// Whether the find bar was filtering the block when the menu opened,
    /// which makes "Copy" and "Copy output" copies of the lines it shows —
    /// and the two rows say so.
    pub(super) filtered: bool,
    /// "Bookmark" / "Remove bookmark".
    pub(super) bookmark: MouseStateHandle,
    /// "Filter output".
    pub(super) filter: MouseStateHandle,
}

impl BlockMenuState {
    /// Whether the menu is up at all.
    pub(super) fn is_open(&self) -> bool {
        self.on.is_some()
    }

    /// What says one open menu is about the same command as the last.
    ///
    /// The pane and the block, as text, and it lives for exactly as long as
    /// the session does — a block id is handed out in order and never reused,
    /// and means nothing tomorrow. It is what a plugin's key is made of, and
    /// the reason the key can be given to a plugin that was granted nothing:
    /// there is nothing about the command in it to recover.
    pub(crate) fn key(&self) -> String {
        match self.on {
            Some((pane, block)) => format!("{}/{}", pane.as_u64(), block.get()),
            None => String::new(),
        }
    }

    /// The block it is up on, when it is up on one of this pane's.
    pub(super) fn block_in(&self, pane: PaneId) -> Option<BlockId> {
        self.on
            .filter(|(on, _)| *on == pane)
            .map(|(_, block)| block)
    }

    /// Drops every hover and press the popup was holding, for the reason
    /// [`MenuState::forget_hover_state`] does.
    fn forget_hover_state(&self) {
        for state in [
            &self.copy,
            &self.copy_command,
            &self.copy_output,
            &self.copy_directory,
            &self.copy_branch,
            &self.scroll_top,
            &self.scroll_bottom,
            &self.rerun,
        ] {
            state.lock().reset_interaction_state();
        }
    }
}

/// The facts about a block that are not the rows it printed.
///
/// Read out of the history on demand, so that a command about a block does not
/// need the menu to have opened on it first. Owned rather than borrowed
/// because the caller goes on to touch `&mut self`.
struct BlockFacts {
    /// The command line, when the shell said what it was.
    command: Option<String>,
    /// Where the shell was when the block opened, when it said.
    directory: Option<std::path::PathBuf>,
    /// Whether that is a directory on another machine, as
    /// [`BlockMenuState::elsewhere`] is.
    elsewhere: bool,
    /// Which of the block's rows the command's own output starts on.
    output_from: Option<usize>,
}

/// Which options the command line put on screen without adopting them.
///
/// An override is a way to look at a frame, so it must never become what the
/// next launch does — and every menu click writes the *whole* options snapshot
/// back, so "never saved" cannot be arranged by simply not saving it once.
/// [`Workspace::persisted`] is what keeps the promise, and this is what it
/// reads: one flag per option a flag can set, cleared the moment a person
/// chooses that option for themselves.
///
/// One struct rather than three booleans on [`Workspace`], because the three
/// obey the same three rules and the second and third were added by copying
/// the first. A fourth overridable option adds a field here and nothing else.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct Overridden {
    density: bool,
    granularity: bool,
}

impl Overridden {
    /// Only the density.
    const DENSITY: Self = Self {
        density: true,
        granularity: false,
    };
    /// Only the granularity.
    const GRANULARITY: Self = Self {
        density: false,
        granularity: true,
    };

    /// Whether nothing at all is overridden.
    fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// Marks every flag `also` marks, leaving the rest alone.
    fn mark(&mut self, also: Self) {
        self.density |= also.density;
        self.granularity |= also.granularity;
    }

    /// Clears every flag `chosen` marks, and says whether that changed
    /// anything.
    ///
    /// The answer is what tells [`Workspace::apply_option`] that a click it is
    /// about to discard as a no-op was in fact a choice worth saving.
    fn clear(&mut self, chosen: Self) -> bool {
        let before = *self;
        self.density &= !chosen.density;
        self.granularity &= !chosen.granularity;
        *self != before
    }
}

/// What makes the last write asked for the one the file ends up holding.
///
/// **A number on its own is not enough, and that is the whole of this type.**
/// Every write is a background task, and a task that has been overtaken has
/// nothing to do — so each carries the number it was asked at and looks at the
/// last number asked for before writing. That much was here before. What it
/// could not do is *order* the two writes it does allow: a task that looked
/// while it was still the latest is free to be descheduled between the look
/// and its `rename`, and the later task, which looked afterwards and was also
/// the latest when it did, can then land first and be overwritten by the
/// earlier snapshot. The file settles on the state before the last click and
/// stays there — which is exactly what a person sees as "the setting did not
/// stick", and what a test that reads the file sees as the value it asked for
/// never arriving.
///
/// So the look and the write are one step, under [`SaveOrder::writing`]. A
/// task only writes while holding that lock and only while it is still the
/// last one asked for, and both facts are true at the same instant. Any task
/// asked for earlier than one that has already written finds a larger number
/// when its turn at the lock comes and does nothing; any task asked for later
/// waits at the lock until the write in progress is finished and then
/// overwrites it. Either way the bytes on disk are the last snapshot asked
/// for.
///
/// The lock is per file, not per process: one of these belongs to the settings,
/// another to the session and another to the login entry, because they are
/// separate targets and none has to wait on the others.
#[derive(Debug, Default)]
struct SaveOrder {
    /// How many writes have been asked for.
    ///
    /// Only ever increases, which is what lets a task compare its own number
    /// with it and know whether it has been overtaken.
    asked_for: AtomicU64,
    /// How many of those have reached [`Self::write_if_last`] and returned,
    /// written or overtaken. Equal to `asked_for` exactly when nothing is in
    /// flight, which is what a reader of the same file waits for.
    finished: AtomicU64,
    /// Held across the decision *and* the write.
    ///
    /// A `()` because it guards an order rather than a value: the state being
    /// protected is the file, and the file is not something this type can
    /// hold.
    writing: Mutex<()>,
}

impl SaveOrder {
    /// Records that a write has been asked for and hands back its number.
    ///
    /// Called on the thread the change was made on, *before* the task is
    /// spawned, so that a write asked for later is already counted by the time
    /// an earlier task reaches the lock.
    fn ask(&self) -> u64 {
        self.asked_for.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// Runs `write` unless a later write has been asked for since, with every
    /// other write to the same file held off until it returns — and hands
    /// back what it returned, or `None` for a write that was overtaken.
    ///
    /// Blocking, on both counts: the lock is waited for and `write` is a file
    /// being written. This belongs on the background pool.
    ///
    /// A poisoned lock is taken anyway. It guards no data — see
    /// [`SaveOrder::writing`] — so the only thing a panicking writer leaves
    /// behind is a file that may not have been written, and refusing every
    /// later save because of it would turn one lost write into all of them.
    fn write_if_last<T>(&self, asked_at: u64, write: impl FnOnce() -> T) -> Option<T> {
        let _ordered = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let written = self.is_last(asked_at).then(write);
        self.finished.fetch_add(1, Ordering::Relaxed);
        written
    }

    /// Whether nothing has been asked for since `asked_at`.
    ///
    /// What the answer [`Self::write_if_last`] brought back is weighed by
    /// once it is home: a write that was the last when it ran has been
    /// followed by another if this says no, and that one's answer is the
    /// one that says what the target holds.
    fn is_last(&self, asked_at: u64) -> bool {
        self.asked_for.load(Ordering::Relaxed) == asked_at
    }

    /// How many writes have been asked for, when every one of them has run
    /// or been overtaken; `None` while one is still on its way.
    ///
    /// What a look at the same file is stamped with before it reads, so that
    /// a look which may have read across one of this window's own writes can
    /// be told from one that cannot: see `settings::watch::Watch::start`.
    fn quiet_at(&self) -> Option<u64> {
        let asked = self.asked_for.load(Ordering::Relaxed);
        (asked == self.finished.load(Ordering::Relaxed)).then_some(asked)
    }

    /// Whether every write asked for has run or been overtaken.
    ///
    /// What a reload of the same file checks before adopting what it read:
    /// a file read while an edit is still on its way to disk is the file
    /// from before the edit, and adopting it would take the edit back.
    fn is_settled(&self) -> bool {
        self.asked_for.load(Ordering::Relaxed) == self.finished.load(Ordering::Relaxed)
    }
}

/// Writes what `pending` holds to the settings at `path`, leaving it there
/// until it is on disk — and says whether a grant was set aside, or why
/// nothing was written and whether that was another Crook's lock.
///
/// A copy is written, and the changes stay where they are until they have
/// landed: a look at the file taken while this is being written still sees
/// them, and a save that fails has nothing to put back.
fn write_settings(path: &Path, pending: &Mutex<Changes>) -> Result<bool, (String, bool)> {
    let changes = pending
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    match Settings::write_changes(path, &changes) {
        Ok(applied) => {
            pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .forget_written(&changes, &applied);
            Ok(applied.set_aside())
        }
        Err(error) => {
            log::warn!("could not save the settings: {error:#}");
            let busy = error.downcast_ref::<crate::settings::LockBusy>().is_some();
            Err((format!("{error:#}"), busy))
        }
    }
}

/// The presses of Open at login on their way to the login entry, and what the
/// entry holds once they have landed.
///
/// What the entry holds is not always the press before the last one. A press
/// that a later one overtook writes nothing, and a press the system refused
/// leaves the entry as it was, so after on, off and on in quick succession the
/// entry can still hold the first on while the last is refused. A refusal
/// therefore puts the switch on [`Self::holds()`] rather than back one press.
/// See [`Workspace::adopt_login_item`].
#[derive(Debug)]
struct LoginEntry {
    /// The order the writes reach the system in: each waits for the one
    /// before it, and one a later press has overtaken writes nothing.
    writes: SaveOrder,
    /// Whether the entry is in place: what the settings said when the window
    /// opened, which is the last this window knows of it, and after that the
    /// value of every write the system took. Each is set under
    /// [`SaveOrder::writing`], so they arrive here in the order they landed
    /// on disk.
    holds: AtomicBool,
}

impl LoginEntry {
    /// An entry that `holds` what the settings say the window opened with.
    fn new(holds: bool) -> Self {
        Self {
            writes: SaveOrder::default(),
            holds: AtomicBool::new(holds),
        }
    }

    /// Asks `apply` to switch the entry to `enabled` unless a later press has
    /// been asked for since `asked_at`, and remembers `enabled` if the system
    /// took it. `None` for a press that was overtaken.
    ///
    /// Blocking, like [`SaveOrder::write_if_last`]: this belongs on the
    /// background pool.
    fn write_if_last(
        &self,
        asked_at: u64,
        enabled: bool,
        apply: fn(bool) -> Result<(), String>,
    ) -> Option<Result<(), String>> {
        self.writes.write_if_last(asked_at, || {
            let applied = apply(enabled);
            if applied.is_ok() {
                // Relaxed is enough: this is read on the window's thread once
                // the answer is home, and the answer is handed over after it.
                self.holds.store(enabled, Ordering::Relaxed);
            }
            applied
        })
    }

    /// Whether the entry is in place, as of the last write the system took.
    fn holds(&self) -> bool {
        self.holds.load(Ordering::Relaxed)
    }
}

/// The read of PRIMARY on its way for a middle press, and where its answer
/// goes. See [`Workspace::paste_primary`].
struct PrimaryPaste {
    /// The pane the answer is pasted into: the one pressed last, which the
    /// press focused.
    pane: PaneId,
    /// [`crate::clipboard::primary_taken`] when the read began: which taking
    /// of PRIMARY by this window it was asked after.
    taken: u64,
}

/// What one window is opened with, as one argument.
///
/// Values that arrive together, are read once each, and travel from whoever
/// built them to [`Workspace::new`] with nothing in between looking at them.
/// Passing them separately put that function over clippy's argument limit,
/// and grouping them says something true: they are the opening, not so many
/// unrelated parameters. `Launch` in `crate::lib` is the same answer to the
/// same question one layer up.
pub struct Opening {
    /// The options this window starts with.
    pub settings: Settings,
    /// Which build is running, for the About page.
    pub channel: Channel,
    /// Every plugin this window carries: the ones in the box, then the ones a
    /// person installed.
    ///
    /// A list rather than something read here, because what is in it is not
    /// one thing — a list in the source and a directory somebody has to have
    /// gone and looked in — and a window that read a directory would be a
    /// window no test could give a plugin to.
    pub plugins: Vec<Box<dyn crate::plugin::Plugin>>,
    /// The installed plugins the registry has **withdrawn**, and why, by
    /// `owner/name`.
    ///
    /// Read off the store's copy of the index rather than over the network,
    /// because a yank has to be honoured on a machine that is offline and on
    /// the launch after the registry said so. An index nobody has fetched
    /// withdraws nothing, which is the safe direction: a list that cannot be
    /// read is never a reason to stop running something somebody installed.
    pub withdrawn: BTreeMap<String, String>,
    /// What the registry offers, as of the same copy of the index.
    ///
    /// Read off disk beside [`withdrawn`](Self::withdrawn) and for the same
    /// reason: the Plugins page says which installed plugins the registry is
    /// ahead of, and it has to be able to say so on a machine that is offline
    /// and before anybody has pressed anything in the Store. The Store hands
    /// over a fresh one whenever its answer changes — see [`Workspace::hear`].
    pub heard: Heard,
    /// Where the plugins that are files live: installing writes there,
    /// removing deletes there, and "is it installed" is asked there once, at
    /// the opening, for every plugin the window carries.
    ///
    /// Handed in rather than looked up, for the reason the plugins are: a
    /// window that found the directory for itself would be one every test
    /// reads the data directory of whoever runs it through, and one a test
    /// could uninstall a real plugin through. `None` is a window that has
    /// no such place, and says so rather than guessing: a test, a picture
    /// of the application drawn without this machine's plugins, a machine
    /// with no data directory.
    pub plugins_directory: Option<PathBuf>,
}

/// The window's root view.
pub struct Workspace {
    tabs: TabStrip,
    /// One mouse state per section button, made the first time it is drawn.
    section_buttons: std::cell::RefCell<HashMap<String, MouseStateHandle>>,
    /// Every text field a section brought with it, in the order they were
    /// first drawn: which section it belongs to, its own name, and the editor
    /// behind it.
    ///
    /// Held here rather than by the sections, because `sync_input_keys` has to
    /// be able to take the keyboard *away* from every one of them and it can
    /// only reach what the workspace holds.
    fields: std::cell::RefCell<Vec<(String, String, TextInput)>>,
    /// Which field of each section was pressed last.
    ///
    /// Per section, because a section is one screen: the field a person was
    /// typing into in the settings is not a claim about the plugins. A section
    /// with nothing recorded gives the keyboard to the first field it drew,
    /// which for every section Crook ships is its only one.
    focused_field: std::cell::RefCell<HashMap<String, String>>,
    /// Which section of the sidebar is showing, by its `owner/entry` key, or
    /// `None` for the tabs.
    ///
    /// A key rather than an id, for the reason the settings page's is: the
    /// sections come from a slot, so a key whose section has gone — the plugin
    /// was switched off while it was showing — reads as `None` and the window
    /// goes back to the tabs.
    section: Option<String>,
    fonts: Fonts,
    /// The faces and the cell every pane's grid is drawn with, resolved once at
    /// startup because measuring one is a search through the font database.
    cell_font: CellFont,
    git: ModelHandle<GitModel>,
    /// The shells behind the panes.
    terminals: ModelHandle<TerminalModel>,
    /// The command line being composed in each pane.
    ///
    /// One per pane and never one per tab: a split gives the new pane a field
    /// of its own, with its own undo stack and its own history, which is what
    /// makes two panes of the same tab two places to work rather than one.
    inputs: HashMap<PaneId, TextInput>,
    /// The line each pane opened by `crook tab new` runs at its shell's first
    /// prompt, while it waits for one. Already typed into that pane's field;
    /// kept here to know it is still the line the field holds. See
    /// [`Self::run_at_first_prompt`].
    first_lines: HashMap<PaneId, String>,
    /// What the newest command a clear let go of exited with, for each pane
    /// cleared with a command among its blocks.
    ///
    /// Clearing a pane at rest leaves no command in its history, and a
    /// `pane.wait --until finished` asked after it would otherwise wait for
    /// a command nobody is going to run: the command did finish, and a person
    /// tidying the pane does not undo that. See [`Self::cleared_exit`].
    cleared_exits: HashMap<PaneId, Option<i32>>,
    /// What the control socket's `pane.wait` and `events.follow` are
    /// watching, told here what happens to a pane as it is applied — see
    /// [`Self::apply_terminal_update`] and [`Self::settle`]. Empty while
    /// nobody watches, but for who opened the closed tabs `tab.new` opened.
    watches: Watches,
    /// The questions agents' permission hooks are waiting on, and how the
    /// last ones ended. Ended here when what they were asked in is over —
    /// see [`Self::agent_reported`] and [`Self::settle`]. See
    /// [`crate::control::ask`].
    asks: Asks,
    /// The resume line a restore typed into each pane's field, while nothing
    /// has run in that pane since.
    ///
    /// What makes "Resume every agent" send only what Crook put there: a
    /// field whose text is no longer the line recorded here is one a person
    /// has taken over, and it is theirs to send. See
    /// [`Self::resume_every_agent`].
    resume_offers: HashMap<PaneId, String>,
    /// What was closed this session, newest last, each close in one piece —
    /// a tab, a group or a pane — with where it was: what "Reopen the closed
    /// tab" brings back. See [`super::closed`].
    closed: Closed,
    /// The last answer [`Self::filtered_rows`] worked out, with what it was
    /// worked out from.
    #[allow(clippy::type_complexity)]
    filter_cache: RefCell<
        Option<(
            (
                PaneId,
                BlockId,
                String,
                crate::selection::FindOptions,
                usize,
            ),
            Rc<Vec<usize>>,
            usize,
            usize,
        )>,
    >,
    /// The system clipboard every field copies to and pastes from. One for the
    /// window: see [`Clipboard`].
    clipboard: Clipboard,
    /// The read of PRIMARY in flight that a middle press waits on, while one
    /// is. See [`Self::paste_primary`].
    primary_paste: Option<PrimaryPaste>,

    /// The divider drag in progress, shared by every divider in the window so
    /// that only one can be dragged at a time. See
    /// [`DividerDrag`].
    divider_drag: DividerDrag,
    /// The drag of the tabs panel's edge, held for the same reason.
    panel_resize: PanelResize,
    /// Whether the tabs panel is up over the work while the window is too
    /// narrow to dock it. See [`Self::tabs_panel_folds`].
    ///
    /// The window's own and never written down. Folding is about the room
    /// this window has right now, and the setting is about what the person
    /// wants with room to spare: a press that opened the panel over a narrow
    /// window was not a press that changed their mind about the wide one.
    tabs_drawer_open: bool,
    /// The pointer over the button the header shows while the tabs are
    /// folded away. See [`Self::tabs_drawer_button`].
    tabs_drawer_button: MouseStateHandle,

    /// Makes the last session save the one that lands. See
    /// [`Self::save_session`] and [`SaveOrder`].
    session_saves: Arc<SaveOrder>,
    /// Why the last session save did not land, while it has not: the tabs
    /// on screen will not be back next time, and the one place a person
    /// would learn that is the panel that lists them. Cleared by the next
    /// save that lands. The settings' own is `settings_save_problem`.
    session_problem: Option<String>,
    /// Whether this window writes the session file at all, whatever the
    /// setting says. False for a window a launcher opened, and for one that
    /// left the file to another window until it takes the file back: see
    /// [`Self::stop_saving_the_session`] and
    /// [`Self::keep_the_session_if_its_keeper_closed`].
    saves_session: bool,
    /// Whether this window opened while another one kept the session file,
    /// and left it to that one. See [`Self::leave_the_session`].
    left_the_session: bool,
    /// The lock a window that left the session took when restoring was
    /// turned on in it after the window keeping the file had closed. See
    /// [`Self::keep_the_session_if_its_keeper_closed`]. A window that keeps
    /// the file from the start holds its lock beside the window instead, in
    /// `Shell`, because it is taken before the window exists.
    session_lock: Option<crate::session::Lock>,

    /// How big the window was when it was last laid out, in logical pixels.
    ///
    /// Written by the delegate, which is the only thing told: the size is an
    /// argument to `build_scene` and nothing in the view tree ever sees it. A
    /// cell rather than a field so that recording it costs no `update` and
    /// therefore no frame.
    window_size: Rc<std::cell::Cell<Vector2F>>,
    /// Where the window is on the desktop and what it is doing, as the
    /// windowing layer last said — see [`Self::window_placed`] — which the
    /// session file carries so that the next window opens there.
    ///
    /// `None` until it has said, and in a test or a headless picture, which
    /// have no window to say it: the file then carries the frame's size and
    /// nothing else.
    window_placement: Option<crate::session::Placement>,

    /// Every chord the window answers to: the shipped table, what the
    /// plugins asked for, and what a person wrote in `keybindings.json`.
    ///
    /// Read once, at startup, like the theme and the font family: a file
    /// re-read mid-session would change what a key does between the press and
    /// the release. See [`crate::keybindings`].
    keybindings: Keybindings,

    /// The chords of a sequence that has been started but not finished.
    ///
    /// Empty almost always. While it is not, every keystroke belongs to the
    /// sequence — it completes it, or ends it — which is VSCode's chord mode
    /// and the only state the keyboard has.
    ///
    /// Behind a `RefCell` for the reason the window size is behind a `Cell`:
    /// the window delegate asks what a keystroke means through a *read* of the
    /// workspace, and half a chord is not a change anything on screen is drawn
    /// from — it is the keyboard's own state, written down where the next
    /// press can find it. See [`Self::action_for`], which is the only writer.
    pending_keys: std::cell::RefCell<Vec<Keystroke>>,

    /// The binding being recorded on the Keyboard Shortcuts page, while one is.
    ///
    /// `Some` only while the page is showing and somebody has clicked a chord
    /// to change it. While it is, **every keystroke in the window belongs to
    /// it** — see [`Self::action_for`] — which is the whole point: a chord
    /// that a pane, a panel or a binding would otherwise take is a chord that
    /// could not be recorded, and "any key on any action" means any key.
    ///
    /// Behind a `RefCell` for the reason [`Self::pending_keys`] is: the window
    /// delegate asks what a keystroke means through a *read* of the workspace,
    /// and the chord being spelled is the keyboard's own state.
    recording: std::cell::RefCell<Option<Recording>>,
    /// Whether the chain that re-reads `keybindings.json` while the settings
    /// are showing is already running — one at a time, like the themes'.
    watching_keybindings: bool,
    /// Whether Crook is the terminal the system opens, as of the last time
    /// the settings were shown; `None` where that cannot be asked or made so,
    /// and until it has been. See [`crate::default_terminal`].
    default_terminal: Option<bool>,
    /// What puts Crook's login entry in place or takes it out:
    /// [`crate::login_item::apply`], everywhere but a test.
    ///
    /// A field for the reason [`Self::path_editor`] is one, and because the
    /// real one would leave a login item on the machine running the suite: a
    /// test's says `Ok` to everything until the test says otherwise.
    apply_login_item: fn(bool) -> Result<(), String>,
    /// The presses of Open at login on their way to the system, in the order
    /// they were pressed, and what the entry holds once they have landed.
    /// Its count is also how the system's answer to an earlier press is told
    /// from the last one's. See [`LoginEntry`] and [`Self::adopt_login_item`].
    login_entry: Arc<LoginEntry>,
    /// Why the system refused the last switch of Open at login, which the
    /// row says until it is switched again. See [`Self::adopt_login_item`].
    login_item_refused: Option<String>,
    /// How many answers to a press of Open at login have come back, written
    /// or overtaken, which is what a test waits on.
    #[cfg(test)]
    login_items_answered: u64,
    /// When the bell last made a sound; see [`Self::sound_the_bell`].
    bell_sounded: Option<Instant>,
    /// How many times it has, which is what a test can hear.
    #[cfg(test)]
    bells_sounded: usize,

    /// Whether the desktop is set to dark, as of the last thing the window
    /// said about it.
    ///
    /// Dark until told otherwise, which is what a terminal has always been and
    /// what a desktop that will not answer is taken as. It is one bit rather
    /// than a theme because the *resolution* is
    /// [`Settings::theme_for`](crate::settings::Settings::theme_for), and
    /// keeping a resolved theme here as well would be a second copy of an
    /// answer that already has one.
    system_is_dark: bool,
    /// Whether the window has the desktop's keyboard focus, as of the last
    /// thing the window said about it.
    ///
    /// Focused until told otherwise, which is what every window was before
    /// this was recorded: a desktop that never says leaves the strip exactly
    /// as it always behaved, and a test and a headless picture, which have no
    /// desktop, draw a caret. A window that opens without the keyboard is
    /// told so before its first frame, on Wayland too, where the first word
    /// of focus is otherwise the keyboard arriving; it draws its caret from
    /// the moment the keyboard does arrive, which on X11 and macOS, and on
    /// Wayland for a window opened in front, is as it appears.
    window_focused: bool,
    /// Whether nothing of the window can be seen — minimised, or under other
    /// windows — as of the last thing the window said about it.
    ///
    /// In view until told otherwise, for the reason [`Self::window_focused`]
    /// is focused: a desktop that never says leaves the window drawing as it
    /// always did. See [`Self::set_window_occluded`].
    window_occluded: bool,
    /// The pane that had the keyboard when the window last went behind
    /// something else, until the window comes back.
    ///
    /// What coming back is measured against: the same pane in front again is
    /// a glance, and a pane the strip moved to while nobody was there is
    /// arrived at. See [`Self::set_window_focused`].
    looked_at_when_left: Option<PaneId>,
    /// Where a desktop notification about a pane goes.
    ///
    /// [`Silent`] until the window that runs on a desktop says otherwise —
    /// see [`Self::set_notifier`] — so a test and a snapshot post nothing.
    notifier: Rc<dyn Notifier>,
    /// Which panes have posted a notification lately, so that one which
    /// flaps posts once. See [`crate::notify::QUIET`].
    notified: Cooldown,
    /// Whether a running agent's mark may breathe at all.
    ///
    /// Off until the window on a desktop says otherwise — see
    /// [`Self::let_marks_breathe`] — because a test and a snapshot want the
    /// one frame they draw to be frame zero, the full colour, every time.
    marks_breathe: bool,
    /// Whether the chain that moves the breath is running, so that a second
    /// agent starting while the first still works does not start another.
    breathing: bool,
    /// How many frames that chain has drawn. See
    /// [`crate::plugins::tabs::status_mark`].
    breath: usize,
    /// Whether the caret may blink at all.
    ///
    /// Off until the window on a desktop says otherwise — see
    /// [`Self::start_caret_blink`] — for the reason [`Self::marks_breathe`]
    /// is: a test and a snapshot want a frame rather than a heartbeat.
    carets_blink: bool,
    /// Whether the chain that blinks the caret is running, so that motion
    /// allowed again does not start a second one beside it.
    blinking: bool,
    /// Whether the blink chain's last repaint was for a caret still
    /// blinking, which may have drawn it in the dark half of its blink. See
    /// [`Self::blink_repaints`].
    caret_settling: bool,
    /// Whether the desktop asks for less motion, as last asked: what
    /// [`Motion::System`](crate::settings::Motion::System) does as. No until
    /// it has answered, and where it cannot be asked. See [`crate::motion`].
    desktop_reduces_motion: bool,
    interactions: HashMap<PaneId, PaneInteraction>,
    /// What the mouse is doing to each tab's chrome in the panel.
    ///
    /// Keyed by [`TabId`] and separate from [`Self::interactions`] because it
    /// is a tab-level affordance: in `Panes` granularity the container lifts
    /// while the pointer is over *any* of the tab's rows, which is one piece
    /// of state for several rows rather than one per row.
    tab_chrome: HashMap<TabId, TabInteraction>,
    /// The same, for each group's heading and the box around its members.
    group_chrome: HashMap<GroupId, GroupInteraction>,
    /// The row or heading being dragged in the panel, and where every row was
    /// drawn on the last frame. See [`PanelDrag`](super::tabs_panel::drag).
    ///
    /// On the workspace rather than in the element tree for the reason every
    /// mouse state is: a press is half a gesture, and the tree that saw it is
    /// thrown away before the pointer has moved.
    panel_drag: PanelDrag,
    settings: Settings,
    /// Which build this is, for the settings page's About section. Carried
    /// rather than looked up: nothing else in the view layer knows which
    /// binary started it, and the alternative is a second global.
    channel: Channel,
    /// The release the About page's last check found this build to be behind.
    ///
    /// Not on disk, and not asked for at startup: a window that has not
    /// checked shows no mark, which is the same rule the check itself is
    /// under. See [`Workspace::note_newer_release`].
    newer_release: Option<String>,
    /// The folder this run writes its log and its crash reports into, for the
    /// About page to name and open.
    ///
    /// Handed over by the launch rather than looked up, for the reason the
    /// plugins directory is: a test's window, or a snapshot's, writes no log
    /// and must not be pointing at the folder of whoever runs it. `None` is
    /// such a run.
    diagnostics_folder: Option<PathBuf>,
    /// The line under the header about a crash an earlier run left, while
    /// nobody has dismissed it. See [`crash_note`].
    crash_note: Option<CrashNote>,
    /// The line under the header that says another window keeps the session,
    /// until it is dismissed. See [`session_note`].
    session_note: Option<SessionNote>,
    /// Which coding agents are installed, where Crook's plugin stands in
    /// each, the tabs a Connect or an Update is running in, and the hint that
    /// offers a connection. See [`connecting`].
    connections: Connections,
    /// The options, kept beside [`Self::settings`] rather than read out of it
    /// on every access. A renderer reads this dozens of times per frame and
    /// wants a `Copy` snapshot, not a borrow of the thing a save is cloning.
    options: TabOptions,
    /// Which of [`Self::options`] came from the command line rather than from
    /// the file. See [`Overridden`].
    overridden: Overridden,
    menu: MenuState,
    /// The settings page: whether it is up, which page it is on, and what the
    /// mouse is doing to each of its controls.
    page: SettingsState,
    /// Every plugin that loaded, and everything they registered.
    ///
    /// Built before the workspace, because a contribution is a closure over
    /// `&Workspace` rather than anything captured — so the registries can be
    /// filled without a workspace to fill them from.
    host: Host,
    /// Which installed plugins the registry has taken back, and why.
    ///
    /// Kept beside the host rather than in it, because it is not a fact about
    /// the plugin system: it is what one *registry* said about a version, read
    /// off a file on this machine, and the host would have to be told about
    /// stores to hold it.
    withdrawn: BTreeMap<String, String>,
    /// What the registry offers and what the store is doing about it, as the
    /// store last said.
    ///
    /// Beside [`Self::withdrawn`] and held for the same reason: the Plugins
    /// page has no handle to the store's model, and reading the index off
    /// disk inside `render` would be a JSON parse per frame.
    heard: Heard,
    /// Everything an action has ever been run *about*, in the order it was
    /// first said, so a [`Subject`] can be an index into it.
    ///
    /// Append-only, for the reason `Host::action_names` is: a subject a card
    /// handed to a button on one frame has to mean the same thing on the frame
    /// the button is pressed, and one that moved would be a Remove that
    /// removed something else.
    subjects: std::cell::RefCell<Subjects>,
    /// Where the plugins that are files live, as the window was opened with.
    ///
    /// See [`Opening::plugins_directory`]: installing writes a module there,
    /// removing deletes a directory from it, and a test that did either to
    /// the folder of whoever ran it would be a test nobody could run twice.
    /// `None` where there is no such place, and both say so rather than
    /// guessing.
    plugins_directory: Option<PathBuf>,
    /// Which of the carried plugins are files in that directory, by
    /// `owner/name`.
    ///
    /// Answered from here rather than from the directory, because the
    /// question is asked on the render path — once per row of the Plugins
    /// list, once per card, and for every sandboxed plugin on every frame
    /// either list is showing — and a `read_dir` per row per frame is a
    /// frame that depends on the disk rather than on what the window was
    /// told. Filled once at the opening, and kept in step by the two
    /// operations that change the answer: installing and removing.
    installed: std::collections::BTreeSet<String>,
    /// The context menu a tab's secondary press opens, and what it is on.
    tab_context_menu: TabContextMenuState,
    /// The worktree menu, which is one entry of that one.
    tab_menu: TabMenuState,
    /// The menu a block opens, which is about that block.
    block_menu: BlockMenuState,
    /// The Themes panel, which is the other surface that lists themes.
    panel: ThemePanelState,
    /// The Changes column: what the focused tab's agent changed.
    changes: ChangesPanelState,
    /// How the Changes column finds, on the background pool, the checkout
    /// the focused pane is in: [`checkout_of`], everywhere but a test.
    ///
    /// A field for the reason [`Self::gh`] is one: a test puts a stand-in
    /// here that says which thread it was asked on, or that holds its answer
    /// the way a mount whose server has gone holds a `stat`.
    find_checkout: Arc<dyn Fn(PathBuf) -> PathBuf + Send + Sync>,
    /// How the file a path in a pane's output names is looked for, on the
    /// background pool: [`Found::at`], everywhere but a test.
    ///
    /// A field for the reason [`Self::find_checkout`] is one: a test puts a
    /// stand-in here that says which thread it was asked on, or that holds
    /// its answer the way a mount whose server has gone holds a `stat`.
    look_for_file: Arc<dyn Fn(&Path) -> Found + Send + Sync>,
    /// The editor a path in a pane's output opens in:
    /// [`Editor::from_environment`], everywhere but a test, which cannot set
    /// `$VISUAL` for one window without setting it for every test running
    /// beside it.
    path_editor: fn() -> Option<Editor>,
    /// Every theme that can be chosen, as of the last time a surface that
    /// lists them was opened.
    ///
    /// One list for both surfaces. Reading it walks a directory, so it is not
    /// read on the render path; refreshing it on the gestures that can precede
    /// choosing a theme is the same trade the settings page already made, and
    /// keeping *one* of it is what stops the panel and the page from
    /// disagreeing about what exists.
    themes: Vec<Available>,
    /// The files in the themes folder that are not themes yet, read with
    /// [`Self::themes`] and shown under them, so the person who just saved a
    /// file with a mistake in it sees the mistake where they are looking.
    unreadable_themes: Vec<crate::theme::Unreadable>,
    /// The theme that was in force when the creator opened, to put back if it
    /// is cancelled.
    theme_before_draft: Option<String>,
    /// Where themes are read from and written to.
    ///
    /// Carried rather than asked for each time, because a test must be able to
    /// point it somewhere else: a list read from the real folder would assert
    /// something about the machine running the test, and a creator test would
    /// write a theme into the folder of whoever ran it. `Settings` has the
    /// same seam for the same reason.
    themes_directory: Option<PathBuf>,
    /// Where a worktree Crook makes is checked out.
    ///
    /// Resolved once, at startup, for the reason the themes folder is: it is a
    /// property of the machine rather than of a frame. `None` on a machine
    /// with no data directory, where the creator has nowhere to put one and
    /// says so rather than guessing.
    worktrees_directory: Option<PathBuf>,
    /// The program "Check pull request" asks: the person's own `gh`, found on
    /// `PATH` when it runs.
    ///
    /// A field for the reason the two directories above are fields: a test
    /// points it at a fake, and a check that asked the real one would assert
    /// something about the network and the account of whoever ran the test.
    gh: String,
    /// Where the worktree creator looks for the agents it offers, in place of
    /// [`crate::agent::search_path`]. For a test, which must find the agent it
    /// wrote and not whichever ones the machine running it has.
    agent_directories: Option<crate::agent::SearchPath>,
    /// The locks this window took on the checkouts it made, until it takes
    /// them off. See [`HeldLocks`].
    held: HeldLocks,
    /// Makes the last settings save the one the file ends up holding.
    ///
    /// Browsing themes with the arrow keys asks for one save per keystroke,
    /// which is exactly the case `save_settings` said it would need this for.
    ///
    /// An `Arc<SaveOrder>` rather than a `Cell`, because the deciding and the
    /// writing both happen on the worker. See [`SaveOrder`].
    saves: Arc<SaveOrder>,
    /// What this window changed in the settings and no save has written yet.
    ///
    /// Shared with the saves, because the one that writes is the last one
    /// asked for — [`SaveOrder`] — and a save that was overtaken must not take
    /// its change with it: each click adds what it changed here, and the save
    /// that writes takes all of it. One that fails puts it back. See
    /// [`Self::save_settings`].
    settings_changes: Arc<Mutex<Changes>>,
    /// The look at `settings.json` for what other windows, the command line
    /// and a person's editor changed in it, while there is a file to look at.
    /// See [`Self::adopt_settings_file`].
    settings_watch: Option<SettingsWatch>,
    /// The same, for the keybindings file, which is written by the same rule
    /// and by a different set of clicks.
    keybinding_saves: Arc<SaveOrder>,
    /// Every edit to the keybindings not yet on disk, which each save carries
    /// whole. See [`Self::save_keybindings`].
    unwritten_keybindings: Option<PendingSave>,
    /// How many times the bindings have been read afresh, so that a save
    /// coming home to bindings read since does not take edits off them.
    keybindings_epoch: u64,
    /// The file as the page last read it while an edit was still to be
    /// written, so that the edit is tried again once each time it changes.
    keybindings_tried_over: Option<Keybindings>,
    /// Why the last save of the settings did not land, while it has not: a
    /// folder that cannot be written to, a full disk. The option was applied
    /// to the window regardless, so without this the person sees it work and
    /// finds it gone on the next launch, with the only word about why in a
    /// log they may not know exists. Cleared by the next *settings* save that
    /// lands.
    settings_save_problem: Option<String>,
    /// The same, for the keybindings file.
    ///
    /// Apart from the settings' own because the two are different files
    /// that fail apart: one field for both was cleared by whichever landed,
    /// so a chord written to a keybindings file that could be written took
    /// down the word that the settings were still going nowhere.
    keybindings_save_problem: Option<String>,
    /// How far the tabs panel's list has been scrolled.
    ///
    /// On the workspace rather than inside the panel module for the reason
    /// every mouse state is: the element tree is rebuilt on every render, and
    /// a scroll offset that lived in it would snap back to the top on the
    /// frame the scroll itself caused.
    panel_scroll: ScrollStateHandle,
    /// Where the panel drew each of its rows on the last frame, so that a
    /// selection made with the keyboard can be scrolled to. See
    /// [`RowGeometry`].
    panel_rows: RowGeometry,
    /// The box above the list: what has been typed into it, and whether the
    /// keyboard is its.
    ///
    /// Beside the panel's scroll offset and its row geometry rather than
    /// inside the panel module, for the reason both of those are: the element
    /// tree is rebuilt on every render, so anything a keystroke changes has to
    /// outlive the element that saw it.
    panel_search: SearchState,
    /// The row the pointer is on, if the detail card is armed.
    hovered_row: Option<PaneId>,
    /// The row the pointer is on, whatever the card's option says: what
    /// keeps a list sorted by activity from moving under a hand. See
    /// [`Self::keep_sorted`].
    pointer_row: Option<PaneId>,
    /// Whether the list is owed a sort it was not given, because the pointer
    /// was on it or a row was being carried.
    sort_waits: bool,
    /// Whether the focused pane's row is to be brought into view once the
    /// frame that moves it has been drawn: a sort moved the rows, and where
    /// they are now is something only that frame knows.
    reveal_row: bool,
    /// The home directory, resolved once.
    ///
    /// Every row abbreviates its working directory against it, and
    /// `std::env::home_dir` is a `getpwuid_r` fallback on Unix and a shell-API
    /// call on Windows — a syscall per row per frame if it is asked on the
    /// render path. It does not change while the process runs.
    home: Option<PathBuf>,
    new_tab: MouseStateHandle,
    /// The room the tab list leaves under itself, whose secondary press opens
    /// the options menu.
    ///
    /// A handle of its own rather than the `+`'s, for the reason
    /// [`MenuState`] is written out one field at a time: two controls sharing
    /// one state is how a press on either of them starts being dropped.
    panel_ground: MouseStateHandle,
    quit: QuitRequest,
    /// The window this is drawn in, for the header to move and maximise.
    window: WindowHandle,
    /// Where this build's platform puts a window's controls.
    ///
    /// A field rather than [`ControlLayout::host`] read at the point of use,
    /// so `--controls` can lay this window out as another platform's. What is
    /// left of that difference is macOS's reservation for its traffic lights,
    /// which is invisible on the other two platforms and can only be looked at
    /// by asking for it.
    control_layout: ControlLayout,
    /// The question a close is waiting on, while one is: something it would
    /// end is still working. See [`closing`].
    ///
    /// Beside the menus rather than in one, because it is not about a place
    /// in the window: the desktop can ask the window to close whatever is
    /// showing in it, and a close from the palette, a chord or a row's × all
    /// wait on the same card.
    closing: Option<Question>,
    /// The card an agent's question is answered on, while it is up. See
    /// [`answering`].
    ///
    /// Beside the close question, which beats it: a close takes it down, and
    /// it does not open over one.
    ask_card: Option<AskCard>,
    /// The list of every question the window holds, while it is up: the
    /// popup's other face. Under the card while a card it opened is up, and
    /// drawn again when that card goes. See [`answer_list`].
    ask_list: Option<AskList>,
    /// Until when the keys are kept from whatever has the keyboard once the
    /// card is down: [`closing::SETTLE`] after it closed, however it closed,
    /// or after the header's "N waiting" was pressed, and after every key
    /// that came before then. See [`Self::close_ask_card`] and
    /// [`Self::hold_the_keys`].
    keys_held: super::pane_output::KeyHold,
    /// What the header's chip keeps from one frame to the next. See
    /// [`header_chip`](super::header_chip).
    header_chip: HeaderChip,
    /// Which icon-only control the pointer is resting on, and since when:
    /// what every control's name card reads. See [`tooltip`](super::tooltip).
    tips: Tips,
}

/// How Claude Code's notification begins when it has a permission dialog up:
/// "Claude needs your permission to use Bash".
const CLAUDE_PERMISSION: &str = "Claude needs your permission";

/// Whether a row says its agent has an approval up, a dialog whose default
/// a held key would press: Claude Code's permission notification, the
/// "permission to use" a tool Codex's approval hook is said as, Copilot
/// CLI's "requires confirmation", or a question a title asked — Gemini
/// CLI's and codex's, which their titles keep up exactly while it is open.
/// Not Claude Code's "waiting for your input", which is a prompt.
fn asks_for_an_approval(session: &crate::tab::AgentSession) -> bool {
    if session.status != AgentStatus::NeedsInput {
        return false;
    }
    if matches!(session.source, StatusSource::Title(_)) {
        return true;
    }
    session.message.as_deref().is_some_and(|message| {
        message.starts_with(CLAUDE_PERMISSION)
            || message.starts_with("permission to use")
            || message.contains("requires confirmation")
    })
}

impl Workspace {
    /// Builds the workspace, its git model, every plugin in the box, and one
    /// tab to start in.
    pub fn new(
        fonts: Fonts,
        cell_font: CellFont,
        opening: Opening,
        quit: QuitRequest,
        window: WindowHandle,
        ctx: &mut ViewContext<Self>,
    ) -> Self {
        let Opening {
            settings,
            channel,
            plugins,
            withdrawn,
            heard,
            plugins_directory,
        } = opening;

        let git = ctx.add_model(GitModel::new);
        // A branch that arrives, or a diff count that changes, repaints the
        // strip that prints it — and only when it actually changed, because
        // the model checks before it notifies. A branch that changed is also
        // what a pull request's link goes with.
        ctx.observe(&git, |workspace, _, ctx| {
            workspace.forget_moved_pull_requests(ctx);
            ctx.notify();
        });
        // And the end of every cycle, changed or not, is when the Changes
        // column reads its repository again: the one beat the window already
        // keeps, rather than a second one of its own.
        ctx.subscribe_to_model(&git, |workspace, _, _, ctx| workspace.refresh_changes(ctx));

        let terminals = ctx.add_model(TerminalModel::new);
        // Two channels, and they carry different things. The observation is
        // "every pane may look different": a theme's palette reached the
        // shells, or one opened or failed to. The subscription is one pane at
        // a time — the things a shell does that the *strip* has to act on,
        // renaming itself, moving, finishing, and the most frequent of all,
        // its grid changing, which is a frame only if the pane is on screen.
        ctx.observe(&terminals, |_, _, ctx| ctx.notify());
        ctx.subscribe_to_model(&terminals, |workspace, _, update, ctx| {
            workspace.apply_terminal_update(update, ctx);
        });
        // Before any shell can be opened, because a shell reads its startup
        // files once and the model's own default would otherwise decide the
        // first pane of every session for a person who turned this off.
        let login_shell = settings.general().login_shell;
        terminals.update(ctx, |model, _| model.set_shell_login(login_shell));
        // Before the first selection can end, which is a frame away.
        crate::clipboard::use_primary(settings.general().middle_click_paste);
        // Before the first caret is drawn. The desktop has not been asked
        // yet, so "System" moves until it answers otherwise.
        crate::text_input::let_carets_blink(!settings.general().motion.is_reduced(false));

        // Last, and before anything is placed on the workspace: every plugin
        // builds here, and one that owns a model or a view makes it with this
        // context. Nothing it registers can reach the workspace yet — the
        // contributions are closures, and they are not called until there is a
        // frame to draw.
        //
        // The list arrives rather than being read here, because what is in it
        // is not one thing: the plugins in the box are a list in the source,
        // and the ones a person installed are a directory somebody has to have
        // gone and looked in. A window that read a directory would be a window
        // no test could give a plugin to.
        // A withdrawn plugin is carried and not built, which is the same thing
        // being switched off means and is deliberate: the row stays on the
        // Plugins page, with the registry's sentence on its card, rather than
        // the plugin quietly disappearing on the launch after a yank. What it
        // must *not* be is written into `disabled_plugins`, which is a
        // person's own answer and not the registry's — see `Workspace::withdrawn`.
        let mut off: Vec<String> = settings.disabled_plugins().to_vec();
        off.extend(withdrawn.keys().cloned());
        // Asked of the directory once, here, for every sandboxed plugin the
        // window carries: the one somebody is writing runs from wherever
        // `cargo build` put it and is not in there.
        let installed = plugins
            .iter()
            .map(|plugin| plugin.manifest())
            .filter(|manifest| manifest.tier == crook_plugin::Tier::Wasm)
            .filter(|manifest| {
                plugins_directory.as_deref().is_some_and(|root| {
                    crate::plugins::wasm::module_in(root, &manifest.id).is_some()
                })
            })
            .map(|manifest| manifest.id.to_string())
            .collect();
        let host = crate::plugin::load(plugins, &off, settings.plugin_grants().clone(), fonts, ctx);

        let options = settings.tab_options();
        let settings_path = settings.path().map(Path::to_owned);

        // Blocking, and deliberately: one small file, read once, on the same
        // startup path the settings are read on. A run with no settings file
        // to write is an ephemeral one — a test, the headless snapshot — and
        // must not read the keybindings of whoever is running it either; it
        // still gets the shipped table, because a snapshot with no chords at
        // all would be a picture of a different application.
        let mut keybindings = if settings_path.is_some() {
            Keybindings::for_user()
        } else {
            Keybindings::new()
        };
        // After the plugins have built, which is the only moment this is
        // knowable: what a plugin asks for depends on the plugin having
        // loaded, and one that was switched off asks for nothing.
        keybindings.set_plugin_rules(host.suggested_rules());
        let open_at_login = settings.general().open_at_login;
        let mut workspace = Self {
            tabs: TabStrip::new(),
            section: None,
            section_buttons: std::cell::RefCell::new(HashMap::new()),
            fields: std::cell::RefCell::new(Vec::new()),
            focused_field: std::cell::RefCell::new(HashMap::new()),
            fonts,
            cell_font,
            git,
            terminals,
            inputs: HashMap::new(),
            first_lines: HashMap::new(),
            cleared_exits: HashMap::new(),
            watches: Watches::default(),
            asks: Asks::default(),
            resume_offers: HashMap::new(),
            closed: Closed::default(),
            filter_cache: RefCell::new(None),
            clipboard: Clipboard::new(),
            primary_paste: None,
            divider_drag: DividerDrag::new(),
            panel_resize: PanelResize::new(),
            tabs_drawer_open: false,
            tabs_drawer_button: MouseStateHandle::default(),
            session_saves: Arc::default(),
            session_problem: None,
            saves_session: true,
            left_the_session: false,
            session_lock: None,
            keybindings,
            pending_keys: std::cell::RefCell::new(Vec::new()),
            recording: std::cell::RefCell::new(None),
            watching_keybindings: false,
            default_terminal: None,
            apply_login_item: if cfg!(test) {
                |_| Ok(())
            } else {
                crate::login_item::apply
            },
            login_entry: Arc::new(LoginEntry::new(open_at_login)),
            login_item_refused: None,
            #[cfg(test)]
            login_items_answered: 0,
            bell_sounded: None,
            #[cfg(test)]
            bells_sounded: 0,
            window_size: Rc::new(std::cell::Cell::new(Vector2F::zero())),
            window_placement: None,
            system_is_dark: true,
            window_focused: true,
            window_occluded: false,
            looked_at_when_left: None,
            notifier: Rc::new(Silent),
            notified: Cooldown::default(),
            marks_breathe: false,
            breathing: false,
            breath: 0,
            carets_blink: false,
            blinking: false,
            caret_settling: false,
            desktop_reduces_motion: false,
            interactions: HashMap::new(),
            tab_chrome: HashMap::new(),
            group_chrome: HashMap::new(),
            panel_drag: PanelDrag::new(),
            settings,
            channel,
            newer_release: None,
            diagnostics_folder: None,
            crash_note: None,
            session_note: None,
            connections: Connections::default(),
            options,
            overridden: Overridden::default(),
            menu: MenuState::default(),
            page: SettingsState::default(),
            host,
            withdrawn,
            heard,
            subjects: std::cell::RefCell::new(Subjects::default()),
            plugins_directory,
            installed,
            tab_context_menu: TabContextMenuState::default(),
            tab_menu: TabMenuState::default(),
            block_menu: BlockMenuState::default(),
            panel: ThemePanelState::default(),
            changes: ChangesPanelState::default(),
            find_checkout: Arc::new(checkout_of),
            look_for_file: Arc::new(Found::at),
            path_editor: Editor::from_environment,
            themes: crate::theme::available(),
            unreadable_themes: Vec::new(),
            theme_before_draft: None,
            themes_directory: crate::theme::user_themes_directory(),
            worktrees_directory: worktree_store(),
            gh: "gh".to_owned(),
            agent_directories: None,
            held: HeldLocks::default(),
            saves: Arc::default(),
            settings_changes: Arc::default(),
            settings_watch: None,
            keybinding_saves: Arc::default(),
            unwritten_keybindings: None,
            keybindings_epoch: 0,
            keybindings_tried_over: None,
            settings_save_problem: None,
            keybindings_save_problem: None,
            panel_scroll: ScrollStateHandle::default(),
            panel_rows: RowGeometry::new(),
            panel_search: SearchState::default(),
            hovered_row: None,
            pointer_row: None,
            sort_waits: false,
            reveal_row: false,
            home: std::env::home_dir(),
            new_tab: MouseStateHandle::default(),
            panel_ground: MouseStateHandle::default(),
            quit,
            window,
            control_layout: ControlLayout::host(),
            closing: None,
            ask_card: None,
            ask_list: None,
            keys_held: super::pane_output::KeyHold::default(),
            header_chip: HeaderChip::default(),
            tips: Tips::default(),
        };
        workspace.sync_interactions();
        workspace.sync_git(ctx);
        workspace.watch_settings(ctx);
        workspace
    }

    /// The tabs, read-only. Changing them goes through [`Self::apply`].
    pub fn tabs(&self) -> &TabStrip {
        &self.tabs
    }

    /// The families the interface is set in.
    pub fn fonts(&self) -> Fonts {
        self.fonts
    }

    /// The faces and the cell a terminal grid is drawn with.
    pub fn cell_font(&self) -> &CellFont {
        &self.cell_font
    }

    /// Everything the options menu writes, as a snapshot.
    ///
    /// The one thing every renderer reads. Nothing derived from it is cached
    /// anywhere, which is what makes a click on the menu visible in the very
    /// next frame.
    pub fn options(&self) -> TabOptions {
        self.options
    }

    /// The settings, including where they are saved.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Everything the settings page writes that is not a tab option.
    ///
    /// Read straight out of [`Self::settings`] rather than mirrored beside it,
    /// the way `options` is. The mirror exists because every renderer reads
    /// the tab options dozens of times a frame and wants a `Copy` snapshot
    /// rather than a borrow of the thing a save is cloning; one switch on one
    /// page does not earn a second copy to keep in step.
    pub fn general(&self) -> GeneralOptions {
        self.settings.general()
    }

    /// The name of the theme in force.
    ///
    /// The palette on screen rather than the name in the settings file, when
    /// the two differ — which they do under `--theme`, an override that is
    /// deliberately never saved. A panel that outlined the *saved* theme while
    /// a different one was on screen would be telling a person their own
    /// window is wrong.
    pub fn theme_name(&self) -> &str {
        let showing = theme();
        self.themes
            .iter()
            .find(|available| available.theme == showing)
            .map(|available| available.name.as_str())
            .unwrap_or_else(|| self.settings.theme())
    }

    /// Puts a theme on screen, remembers it, and repaints everything.
    ///
    /// Everything: the chrome reads [`theme`] on the next
    /// render, and every shell already running is handed the new palette,
    /// because a grid resolves its colours through the one it was started
    /// with. A theme that stopped at the edge of the terminal would be the
    /// least useful half of a theme.
    ///
    /// A name this machine has no theme for is ignored with a warning rather
    /// than falling back: the file may be one directory away from being put
    /// back, and silently adopting a different theme would lose the choice.
    pub fn set_theme(&mut self, name: &str, ctx: &mut ViewContext<Self>) {
        if !self.show_theme(name) {
            return;
        }

        self.settings.set_theme(name);
        // And into whichever half of the desktop pair is in force, so that a
        // theme chosen while following the system is the one it comes back to
        // the next time the desktop is in this state. Writing both halves
        // would be worse than writing neither: it would silently replace the
        // theme somebody had chosen for the *other* half.
        self.settings.set_system_theme(self.system_is_dark, name);
        self.save_settings(ctx);
        self.sync_palette(ctx);
        ctx.notify();
    }

    /// Puts the theme called `name` on screen, saving nothing, and says
    /// whether there was one: a name this machine has no theme for is a
    /// warning and the theme in force stays.
    fn show_theme(&self, name: &str) -> bool {
        let known = self
            .themes
            .iter()
            .find(|available| available.name == name)
            .map(|available| available.theme);
        let Some(palette) = known.or_else(|| crate::theme::named(name)) else {
            log::warn!("no theme called {name:?} on this machine; keeping the current one");
            return false;
        };
        crate::theme::set_theme(palette);
        true
    }

    /// Records what the desktop is set to, and follows it if it is being
    /// followed.
    ///
    /// Called once when the window opens and again whenever the setting moves.
    /// The resolution itself is [`Settings::theme_for`] — a pure function of
    /// the flag, the pair of names and this one bit — so nothing here decides
    /// anything a test would need a desktop to reproduce.
    pub fn set_system_dark(&mut self, dark: bool, ctx: &mut ViewContext<Self>) {
        self.system_is_dark = dark;
        if !self.general().use_system_theme {
            return;
        }

        let wanted = self.settings.theme_for(dark).to_owned();
        if wanted == self.settings.theme() {
            return;
        }
        self.set_theme(&wanted, ctx);
    }

    /// Records whether the window has the desktop's keyboard focus, and
    /// settles what that moves.
    ///
    /// Window focus is half of looking — see [`Self::looking_at`] — so a
    /// window going behind another takes its focused pane out of sight with
    /// it, and coming back is looking at whichever pane has the keyboard
    /// then: the attention it asked for while nobody was there is answered,
    /// as a tab switch answers it. Coming back is measured against the pane
    /// that had the keyboard on leaving, which is `attend`'s rule for every
    /// settle: when it is the same pane the strip did not move, this is not
    /// *arriving* and a person's own mark on it stays; when the strip moved
    /// while nobody was there — a shell exiting closed the pane, a plugin
    /// switched tabs — the pane in front now is arrived at, mark and all. A
    /// program in the pane that asked for focus reports hears the keyboard go
    /// and come back.
    pub fn set_window_focused(&mut self, focused: bool, ctx: &mut ViewContext<Self>) {
        if self.window_focused == focused {
            return;
        }
        let before = self.looking_at();
        self.window_focused = focused;
        self.report_focus(before, ctx);
        // The rows' counts are for somebody looking at them, and a window
        // behind another has nobody: the gather waits longer while it is.
        self.git
            .update(ctx, |model, _| model.set_window_focused(focused));
        // An input method's composition is the keyboard's, and the keyboard
        // has just gone or come back: what was being composed before belongs
        // to nothing now. A word committed on the way out still arrives, as a
        // commit, whatever was drawn for it.
        for interaction in self.interactions.values() {
            interaction.composition.clear();
        }
        if focused {
            let left = self.looked_at_when_left.take();
            self.attend(left, ctx);
        } else {
            self.looked_at_when_left = before;
        }
        // The count in the header changes with it even when no attention
        // does: the focused pane's own question is on it only while the
        // window is behind something else.
        ctx.notify();
    }

    /// Whether the window has the desktop's keyboard focus, as of the last
    /// thing the window said.
    pub fn is_window_focused(&self) -> bool {
        self.window_focused
    }

    /// Takes the desktop's answer to whether it asks for less motion: `None`
    /// is a desktop that could not be asked, which asks for nothing.
    pub(crate) fn adopt_desktop_motion(
        &mut self,
        answer: Option<bool>,
        ctx: &mut ViewContext<Self>,
    ) {
        let was_still = self.motion_is_reduced();
        self.desktop_reduces_motion = answer.unwrap_or(false);
        if self.motion_is_reduced() != was_still {
            self.apply_motion(ctx);
            ctx.notify();
        }
    }

    /// Records that nothing of the window can be seen any more, or that
    /// some of it can again.
    ///
    /// The breath and the panes read it, since X11 and Windows draw every
    /// frame asked of a window nobody can see. The breath's chain ends while
    /// the window is out of sight and starts again here when it comes back.
    /// A pane's output asks for no frame meanwhile, and its shell builds no
    /// snapshot — see [`Self::pane_can_be_seen`]. Unlike the focus, which
    /// neither reads on purpose: a window behind another but beside it is
    /// where a working agent is watched from.
    ///
    /// Trusted with the panes, the desktop's word costs more when it is
    /// wrong than it did when only the breath heard it: a window said to be
    /// out of sight while somebody can see it draws a pane's output with
    /// the next frame anything else asks for — a key, a click, the focus
    /// moving, a row changing — rather than as it comes. The one way it is
    /// known to be wrong, an X11 answer that lags a restore, crookui puts
    /// right by itself within a second. See `Event::WindowOccluded` for
    /// what each desktop says, and when.
    pub fn set_window_occluded(&mut self, occluded: bool, ctx: &mut ViewContext<Self>) {
        if self.window_occluded == occluded {
            return;
        }
        self.window_occluded = occluded;
        // Said now rather than by the next frame, which is where it is
        // otherwise said: a window out of sight may draw none, and its
        // shells would build a snapshot of every publication until it did.
        // Coming back, the frame asked for below says the same again.
        self.terminals
            .as_ref(ctx)
            .draw_only(|pane| self.pane_can_be_seen(pane));
        if !occluded {
            self.start_breathing(ctx);
            // A find bar over a pane in the window answers the grid as it
            // was when the window went: its repaints were not searched since.
            self.search_grids_on_screen(ctx);
            // The desktop shows the frame it hid, which has the breath where
            // it was when the window went, and every pane as it was then.
            // This one is drawn from what they hold now, the snapshots no
            // publication built meanwhile built on the way.
            ctx.notify();
        }
    }

    /// Hands the workspace the notifier its desktop notifications go to.
    ///
    /// Told rather than found, for the reason the plugins directory is: a
    /// workspace that picked the desktop's own notifier for itself would be
    /// one every test posted a banner from. The window that runs on a
    /// desktop passes [`crate::notify::for_this_desktop`]'s; a test passes a
    /// list.
    pub fn set_notifier(&mut self, notifier: Rc<dyn Notifier>) {
        self.notifier = notifier;
    }

    /// The pane a person is looking at: the one with the keyboard, while the
    /// window has the desktop's. `None` while the window is behind something
    /// else.
    ///
    /// The one answer to "is anybody looking at this pane?" — the bell, the
    /// agent's report, the count in the header and the title all ask it. The
    /// pane with the keyboard alone was the answer once, and it made the
    /// one-pane window the one that could never be waiting: its pane has the
    /// keyboard the whole time somebody is in another application.
    pub fn looking_at(&self) -> Option<PaneId> {
        if !self.window_focused {
            return None;
        }
        self.tabs.focused_pane_id()
    }

    /// Tells the programs that asked for focus reports that the keyboard
    /// moved: the pane looked at `before` hears it leave, and the pane looked
    /// at now hears it arrive.
    ///
    /// xterm's `?1004` is about the terminal's own window; a pane is that
    /// window here, so a split or a tab switch inside a window in front is a
    /// focus change for the two panes it moves between, exactly as the window
    /// going behind another is for the one pane that had the keyboard. Out
    /// before in, which is the order a program between two xterms would see.
    fn report_focus(&self, before: Option<PaneId>, ctx: &ViewContext<Self>) {
        let now = self.looking_at();
        if before == now {
            return;
        }
        let terminals = self.terminals.as_ref(ctx);
        for (pane, focused) in [(before, false), (now, true)] {
            if let Some(handle) = pane.and_then(|pane| terminals.handle(pane)) {
                handle.send_focus(focused);
            }
        }
    }

    /// Turns following the desktop on or off.
    ///
    /// Turning it on applies whichever half the desktop is currently in, which
    /// is the only way the switch can be honest: a toggle that changed nothing
    /// until the next sunset would look broken.
    pub fn set_follow_system_theme(&mut self, follow: bool, ctx: &mut ViewContext<Self>) {
        let mut general = self.general();
        if general.use_system_theme == follow {
            return;
        }
        general.use_system_theme = follow;
        self.set_general(general, ctx);

        if follow {
            let wanted = self.settings.theme_for(self.system_is_dark).to_owned();
            self.set_theme(&wanted, ctx);
        }
    }

    /// Hands the terminals the palette the theme in force resolves to.
    fn sync_palette(&self, ctx: &mut ViewContext<Self>) {
        let palette = crate::terminal_model::crook_palette();
        self.terminals
            .update(ctx, |model, ctx| model.set_palette(palette, ctx));
    }

    /// Which build this is: `dev` or `stable`.
    pub fn channel(&self) -> &'static str {
        self.channel.name()
    }

    /// The channel itself, for the one question that is not about a label:
    /// whether this build is a release that may replace itself. See
    /// [`crate::update::replaceable`].
    pub fn release_channel(&self) -> crate::Channel {
        self.channel
    }

    /// The release a check found this window to be behind, if one has.
    ///
    /// Only ever set by the About page's own check — nothing asks the network
    /// on its own — and read by the sidebar, which marks the button that leads
    /// to the page that can do something about it.
    pub(crate) fn newer_release(&self) -> Option<&str> {
        self.newer_release.as_deref()
    }

    /// What the About page's model found, kept where the sidebar can see it.
    pub fn note_newer_release(&mut self, version: Option<String>, ctx: &mut ViewContext<Self>) {
        if self.newer_release == version {
            return;
        }
        self.newer_release = version;
        ctx.notify();
    }

    /// Where this run's log and crash reports go, and the reports earlier
    /// runs left that nobody has seen — which put a line under the header.
    pub fn set_diagnostics(
        &mut self,
        diagnostics: crate::diagnostics::Diagnostics,
        ctx: &mut ViewContext<Self>,
    ) {
        self.diagnostics_folder = Some(diagnostics.folder);
        self.crash_note = CrashNote::new(diagnostics.crashes);
        ctx.notify();
    }

    /// The folder this run's log and crash reports are in, or `None` for a run
    /// that writes neither.
    pub(crate) fn diagnostics_folder(&self) -> Option<&Path> {
        self.diagnostics_folder.as_deref()
    }

    /// The line about an earlier run's crash, while it is up.
    pub(crate) fn crash_note(&self) -> Option<&CrashNote> {
        self.crash_note.as_ref()
    }

    /// Answers one of the crash line's buttons.
    ///
    /// Both mark the reports seen, so no later window mentions them. Show
    /// opens the folder they are in and leaves the line up, since a file
    /// manager that opened behind the window, or on another desktop, is a
    /// press somebody will want to make again; Dismiss takes the line down.
    fn apply_crash_note(&mut self, action: CrashNoteAction, ctx: &mut ViewContext<Self>) {
        let Some(note) = self.crash_note.as_mut() else {
            return;
        };
        note.mark_seen();
        match action {
            CrashNoteAction::Show => {
                if let Some(folder) = note.folder() {
                    crate::browser::open_folder(folder);
                }
            }
            CrashNoteAction::Dismiss => {
                self.crash_note = None;
                ctx.notify();
            }
        }
    }

    /// What the window knows about connecting agents to it. See
    /// [`connecting`].
    pub(crate) fn connections(&self) -> &Connections {
        &self.connections
    }

    /// The hint that offers to connect an agent, while it may be drawn: not
    /// while a question is waiting, or a card answers one, and not once the
    /// hints are turned off or Not now was said for its agent.
    pub(crate) fn connect_hint(&self) -> Option<&connecting::Hint> {
        let hint = self.connections.hint()?;
        let general = self.general();
        let wanted =
            general.hint_to_connect_agents && !general.agents_not_connected.contains(hint.agent);
        let quiet = self.asks.is_empty() && self.ask_card.is_none();
        (wanted && quiet).then_some(hint)
    }

    /// Where this window looks for agents: the test's own directories in a
    /// test, which looks nowhere without them — a suite that asked the real
    /// `claude` what it has would be asking the person who runs it.
    fn agent_search(&self) -> crate::agent::SearchPath {
        match &self.agent_directories {
            Some(directories) => directories.clone(),
            None if cfg!(test) => crate::agent::SearchPath::default(),
            None => crate::agent::search_path(),
        }
    }

    /// Looks, on the pool, for the agents Crook can connect: a `stat` in
    /// each directory, and nothing run. Once a window.
    fn find_agents(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.connections.start_finding() {
            return;
        }
        let search = self.agent_search();
        let finding = ctx
            .background()
            .spawn(async move { crate::agent::connect::located(&search) });
        ctx.spawn(finding, |workspace, found, ctx| {
            workspace.connections.found_them(found);
            ctx.notify();
        })
        .detach();
    }

    /// Asks every connectable agent installed here what it has, on the pool:
    /// each one's own `plugin list --json`, read-only. Not again within a
    /// minute of the last unless `force`d — after a Connect or an Update
    /// ends, or the page's Check again.
    pub(crate) fn look_at_agents(&mut self, force: bool, ctx: &mut ViewContext<Self>) {
        if !self.connections.start_looking(force, Instant::now()) {
            return;
        }
        let search = self.agent_search();
        let config = self.connections.claude_config();
        let home = self.agents_home();
        ctx.notify();
        let asking = ctx.background().spawn(async move {
            let found = crate::agent::connect::located(&search);
            let said = connecting::ask(&found, &home);
            let updates = config
                .is_some_and(|config| crate::agent::connect::claude_updates_by_itself(&config));
            (found, said, updates)
        });
        ctx.spawn(asking, |workspace, (found, said, updates), ctx| {
            // A tab whose shell marks no commands never says its line ended:
            // what the list says now stands in its place.
            let unmarked = workspace.unmarked_runs(ctx);
            workspace
                .connections
                .looked(found, said, updates, &unmarked);
            ctx.notify();
        })
        .detach();
    }

    /// The panes a Connect or an Update runs in whose shells report no
    /// command marks, so never say that the line ended.
    fn unmarked_runs(&self, app: &AppContext) -> Vec<PaneId> {
        self.connections
            .running_panes()
            .into_iter()
            .filter(|pane| self.shell_marks(*pane, app) != Some(true))
            .collect()
    }

    /// Where the agents are asked and their commands run: home.
    fn agents_home(&self) -> PathBuf {
        self.home()
            .map(Path::to_path_buf)
            .or_else(dirs::home_dir)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    /// The Agents page was shown: its agents are asked what they have.
    fn agents_page_shown(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.settings_are_showing() {
            return;
        }
        let shown = self
            .page
            .selected(&self.host)
            .and_then(|page| self.host.settings_page_key(page));
        if shown == Some(crate::plugins::agents::PAGE_KEY) {
            // A press that has not been heard to end, or that failed, is
            // asked about again whenever the page is looked at: the cached
            // answer is what the row already says.
            let unsettled = self.connections.has_unsettled_outcome();
            self.look_at_agents(unsettled, ctx);
        }
    }

    /// Connects `agent` to Crook, or brings its plugin up to date: opens a
    /// tab named for it and types the agent's own commands into it, sent at
    /// the tab's first prompt. See [`connecting`].
    ///
    /// A person's press, and only a person's: the actions that call this are
    /// answers, which no plugin is handed, and nothing on the control socket
    /// reaches them. A press for an agent whose tab is still running shows
    /// that tab rather than opening another.
    pub(crate) fn connect_agent(&mut self, agent: &str, step: Step, ctx: &mut ViewContext<Self>) {
        if let Some(tab) = self.connections.tab_of(agent)
            && self.tabs.get(tab).is_some()
        {
            self.stop_searching();
            self.show_section(None, ctx);
            self.apply(TabAction::Select(tab), ctx);
            return;
        }
        let Some(located) = self.connections.located(agent).cloned() else {
            // Pressed before the look for the agents came back, which a
            // press on the hint can be: look, then press again for them.
            if self.connections.found().is_none() && self.connections.start_finding() {
                let search = self.agent_search();
                let agent = agent.to_owned();
                let finding = ctx
                    .background()
                    .spawn(async move { crate::agent::connect::located(&search) });
                ctx.spawn(finding, move |workspace, found, ctx| {
                    workspace.connections.found_them(found);
                    if workspace.connections.located(&agent).is_some() {
                        workspace.connect_agent(&agent, step, ctx);
                    }
                })
                .detach();
            }
            return;
        };
        let shell = self.terminals.as_ref(ctx).shell();
        let program = crate::agent::connect::typed_as(&located, shell.as_os_str());
        let Some(line) =
            crate::agent::connect::line(located.agent, step, &program, shell.as_os_str())
        else {
            return;
        };
        // Home, which is where the agent's own commands mean what they say:
        // a project's directory could hold settings of its own.
        let directory = self.agents_home();
        let title = crate::agent::connect::tab_title(located.agent, step);
        // In front, as a file opened from the desktop is: the person is to
        // see what runs, and a settings page over the panes would hide it.
        self.stop_searching();
        self.show_section(None, ctx);
        self.open_tab_in(directory, ctx);
        let (Some(pane), tab) = (self.tabs.focused_pane_id(), self.tabs.active_id()) else {
            return;
        };
        self.rename_tab(tab, Some(title.clone()), ctx);
        self.connections.ran(located.agent, step, tab, pane, title);
        self.run_at_first_prompt(pane, line, ctx);
        ctx.notify();
    }

    /// A command ran to its end in `pane`: when it was a Connect's or an
    /// Update's line, the agent is asked again what it has now.
    fn connection_ran(&mut self, pane: PaneId, exit: Option<i32>, ctx: &mut ViewContext<Self>) {
        if self.connections.finished(pane, exit).is_some() {
            self.look_at_agents(true, ctx);
            ctx.notify();
        }
    }

    /// "Not now" on the hint for `agent`: the hint goes, and is never offered
    /// for that agent again.
    pub(crate) fn not_now_connecting(&mut self, agent: &str, ctx: &mut ViewContext<Self>) {
        let mut general = self.general();
        general.agents_not_connected = general.agents_not_connected.with(agent);
        self.set_general(general, ctx);
        self.connections.withdraw(agent);
        ctx.notify();
    }

    /// Dismiss on the hint for `agent`: down for this window, which offers
    /// it once, and nothing kept.
    pub(crate) fn dismiss_the_hint(&mut self, agent: &str, ctx: &mut ViewContext<Self>) {
        if self.connections.withdraw(agent) {
            ctx.notify();
        }
    }

    /// `pane`'s title says `agent` is at work: the hint goes up over it once
    /// it has said so for [`connecting::HINT_AFTER`] with no hook heard, the
    /// agent is installed here, and nothing more pressing is on screen.
    ///
    /// `agent` is what the pane runs by its command line, read through what
    /// only runs it — `npx`, `env`, `mise x` — as [`crate::agent::program_of`]
    /// reads it. Those copies keep their plugins where the local one does,
    /// in `~/.claude` and its kin, so connecting the local agent connects
    /// them too. An agent over `ssh` is a command line that names `ssh`, and
    /// is never hinted at: connecting this machine's would not connect that
    /// one.
    fn consider_the_hint(
        &mut self,
        pane: PaneId,
        agent: &'static str,
        ctx: &mut ViewContext<Self>,
    ) {
        if !crate::agent::connect::is_connectable(agent) {
            return;
        }
        let general = self.general();
        if !general.hint_to_connect_agents || general.agents_not_connected.contains(agent) {
            return;
        }
        if !self.connections.at_work(pane, agent, Instant::now()) {
            return;
        }
        // A question is the person's to answer first; the next title asks
        // again.
        if !self.asks.is_empty() || self.ask_card.is_some() {
            return;
        }
        if self.connections.found().is_none() {
            self.find_agents(ctx);
            return;
        }
        if self.connections.located(agent).is_none() || self.connections.is_running(agent) {
            return;
        }
        // What the agent's list says decides what is offered, asked once,
        // for this agent, the first time a hint is due: the page may never
        // have been opened in this window.
        match self.connections.looked_at(agent) {
            None => self.look_for_the_hint(agent, pane, ctx),
            Some(connecting::Looked::Asking) => {}
            Some(_) => self.offer_the_hint(agent, pane, ctx),
        }
    }

    /// Asks `agent`'s list, on the pool, what it has, and offers the hint
    /// over `pane` once it answers.
    fn look_for_the_hint(
        &mut self,
        agent: &'static str,
        pane: PaneId,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(located) = self.connections.located(agent).cloned() else {
            return;
        };
        if !self.connections.start_looking_at(agent) {
            return;
        }
        let home = self.agents_home();
        let asking = ctx
            .background()
            .spawn(async move { connecting::ask(std::slice::from_ref(&located), &home) });
        ctx.spawn(asking, move |workspace, said, ctx| {
            for (agent, looked) in said {
                workspace.connections.looked_one(agent, looked);
            }
            workspace.offer_the_hint(agent, pane, ctx);
        })
        .detach();
    }

    /// Puts the hint for `agent` up over `pane`, if its list says what it
    /// should say and nothing has changed since it was due: see
    /// [`Connections::hint_for`].
    fn offer_the_hint(&mut self, agent: &'static str, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let general = self.general();
        if !general.hint_to_connect_agents
            || general.agents_not_connected.contains(agent)
            || self.tabs.pane(pane).is_none()
            || !self.asks.is_empty()
            || self.ask_card.is_some()
            || !self.connections.may_still_offer(agent, pane)
        {
            return;
        }
        let answerable = self
            .host
            .action(&crate::plugins::agents::action("connect"))
            .is_some();
        let Some(hint) = self.connections.hint_for(agent) else {
            return;
        };
        if !answerable {
            return;
        }
        self.connections.offer(agent, pane, hint);
        ctx.notify();
    }

    /// Writes what the agents fixture says into the window, for a picture.
    pub(crate) fn fix_connections(
        &mut self,
        fix: impl FnOnce(&mut Connections, Option<PaneId>),
        ctx: &mut ViewContext<Self>,
    ) {
        let pane = self.tabs.focused_pane_id();
        fix(&mut self.connections, pane);
        ctx.notify();
    }

    /// The shell a new pane runs, which is what a line typed into one is
    /// read by.
    pub(crate) fn shell_for_new_panes(&self, app: &AppContext) -> PathBuf {
        self.terminals.as_ref(app).shell()
    }

    /// Asks the agents nothing, for a picture.
    pub fn hold_agent_looks(&mut self) {
        self.connections.hold();
    }

    /// Makes the window read Claude Code's files from `config`. A test's.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn set_claude_config(&mut self, config: PathBuf) {
        self.connections.set_claude_config(Some(config));
    }

    /// The window's connections, to change. A test's.
    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn connections_mut(&mut self) -> &mut Connections {
        &mut self.connections
    }

    /// The settings page's state.
    /// Why a save of the settings or the keybindings failed, while changes
    /// are not reaching the disk: the settings' first, since every page's
    /// options go there. See `settings_save_problem`.
    pub(crate) fn save_problem(&self) -> Option<&str> {
        self.settings_save_problem
            .as_deref()
            .or(self.keybindings_save_problem.as_deref())
    }

    /// Takes the word back from a settings save on the pool: a failure is
    /// shown, and a save that landed clears the one before it. A save that
    /// was overtaken says nothing, because the one that overtook it will.
    fn note_settings_save(
        &mut self,
        outcome: Option<Result<(), String>>,
        ctx: &mut ViewContext<Self>,
    ) {
        if let Some(outcome) = outcome
            && Self::took(&mut self.settings_save_problem, outcome)
        {
            ctx.notify();
        }
    }

    /// The same, for a keybindings save, which answers for its own file
    /// only.
    fn note_keybindings_save(
        &mut self,
        outcome: Option<Result<(), String>>,
        ctx: &mut ViewContext<Self>,
    ) {
        if let Some(outcome) = outcome
            && Self::took(&mut self.keybindings_save_problem, outcome)
        {
            ctx.notify();
        }
    }

    /// Puts a save's outcome where its file's problem is kept, and says
    /// whether that changed anything.
    fn took(problem: &mut Option<String>, outcome: Result<(), String>) -> bool {
        let now = outcome.err();
        let changed = *problem != now;
        *problem = now;
        changed
    }

    /// Why the last session save failed, while the tabs are not being
    /// remembered. See `session_problem`.
    pub(crate) fn session_problem(&self) -> Option<&str> {
        self.session_problem.as_deref()
    }

    /// [`Self::note_settings_save`], for the session file.
    fn note_session_save(
        &mut self,
        outcome: Option<Result<(), String>>,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(outcome) = outcome else {
            return;
        };
        let problem = outcome.err();
        if problem != self.session_problem {
            self.session_problem = problem;
            ctx.notify();
        }
    }

    pub(crate) fn settings_page(&self) -> &SettingsState {
        &self.page
    }

    /// How many worktrees the menu has read, or `None` while it is still
    /// reading or has nothing to read.
    ///
    /// For a test, which otherwise has to infer this from pixels — and the
    /// window behind a popup is still in the scene, so "the menu does not say
    /// it is reading" is not the same question.
    #[cfg(test)]
    pub fn worktrees_listed(&self) -> Option<usize> {
        match &self.tab_menu.contents {
            Contents::Ready(worktrees) => Some(worktrees.len()),
            _ => None,
        }
    }

    /// The branches the menu has marked `merged`, in name order, or `None`
    /// until the proof has come back. For a test.
    #[cfg(test)]
    pub fn worktrees_landed(&self) -> Option<Vec<String>> {
        let mut landed: Vec<String> = self.tab_menu.landed.as_ref()?.keys().cloned().collect();
        landed.sort();
        Some(landed)
    }

    /// The branches "Delete N merged branches…" counts, in name order. For a
    /// test.
    #[cfg(test)]
    pub fn worktree_branches_deletable(&self) -> Vec<String> {
        super::tab_menu::deletable_branches(&self.tab_menu)
            .iter()
            .map(|landed| landed.branch().to_owned())
            .collect()
    }

    /// The branches the question about deleting them would delete, in name
    /// order — at most six of what [`Self::worktree_branches_deletable`]
    /// answers — or nothing when that question is not being asked. For a
    /// test.
    #[cfg(test)]
    pub fn worktree_branches_asked_about(&self) -> Vec<String> {
        match &self.tab_menu.pruning {
            Pruning::Ready { going, .. } if self.tab_menu.mode == WorktreeMode::Pruning => going
                .iter()
                .map(|landed| landed.branch().to_owned())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Whether the menu is asking about deleting those, or deleting them.
    /// For a test.
    #[cfg(test)]
    pub fn worktree_menu_is_pruning(&self) -> bool {
        self.tab_menu.mode == WorktreeMode::Pruning
    }

    /// Which question about a task the menu is asking — `(discard, losing)`,
    /// where `losing` is Discard's second — or `None` when it is asking
    /// neither. For a test.
    #[cfg(test)]
    pub fn worktree_menu_finishing(&self) -> Option<(bool, bool)> {
        match self.tab_menu.mode {
            WorktreeMode::Finishing { discard, losing } => Some((discard, losing)),
            _ => None,
        }
    }

    /// Whether that question has finished looking at the checkout. For a
    /// test.
    #[cfg(test)]
    pub fn worktree_finish_is_ready(&self) -> bool {
        matches!(self.tab_menu.finishing, Finishing::Ready(_))
    }

    /// Where the creator offers to start a branch from: what each row says,
    /// the ref it would hand git — `None` for the tab's own `HEAD` — and the
    /// badge on its right, which is what marks the default branch. For a test.
    #[cfg(test)]
    pub fn worktree_bases(&self) -> Vec<(String, Option<String>, Option<&'static str>)> {
        self.tab_menu
            .bases
            .iter()
            .map(|base| (base.label.clone(), base.reference.clone(), base.badge))
            .collect()
    }

    /// Which of them is picked, while the creator is up. For a test.
    #[cfg(test)]
    pub fn worktree_base(&self) -> Option<usize> {
        (self.tab_menu.mode == WorktreeMode::Creating).then_some(self.tab_menu.base)
    }

    /// Whether the menu is asking about removing a checkout. For a test.
    #[cfg(test)]
    pub fn worktree_menu_is_confirming(&self) -> bool {
        matches!(self.tab_menu.mode, WorktreeMode::Removing { .. })
    }

    /// Whether the menu is asking about removing every free checkout at once.
    /// For a test.
    #[cfg(test)]
    pub fn worktree_menu_is_tidying(&self) -> bool {
        matches!(self.tab_menu.mode, WorktreeMode::Tidying)
    }

    /// How many checkouts that question would take, once it has looked in all
    /// of them, and `None` while it is still looking. For a test.
    #[cfg(test)]
    pub fn worktrees_going(&self) -> Option<usize> {
        match &self.tab_menu.sweep {
            Sweep::Ready { going, .. } => Some(going.len()),
            Sweep::Counting { .. } | Sweep::Removing { .. } => None,
        }
    }

    /// How far the sweep has got — `(done, of)` — while it is looking in the
    /// checkouts or removing them, and `None` when it is doing neither. For a
    /// test, which is how the trail is checked without counting pellets.
    #[cfg(test)]
    pub fn worktrees_swept(&self) -> Option<(usize, usize)> {
        if self.tab_menu.mode != WorktreeMode::Tidying {
            return None;
        }
        match &self.tab_menu.sweep {
            Sweep::Counting { looked, of } => Some((*looked, *of)),
            Sweep::Removing { done, of, .. } => Some((*done, *of)),
            Sweep::Ready { .. } => None,
        }
    }

    /// Whether the sweep has been told to stop and is finishing the checkout
    /// in flight. For a test.
    #[cfg(test)]
    pub fn worktree_sweep_is_stopping(&self) -> bool {
        matches!(self.tab_menu.sweep, Sweep::Removing { stopping: true, .. })
    }

    /// Whether the menu is waiting on git, which is when the pirate chews.
    /// For a test.
    #[cfg(test)]
    pub fn worktree_menu_is_busy(&self) -> bool {
        self.tab_menu.is_busy()
    }

    /// How many frames into his bite the pirate is. For a test.
    #[cfg(test)]
    pub fn worktree_menu_chomp(&self) -> usize {
        self.tab_menu.chomp
    }

    /// Whether the confirmation has already been refused once, which is what
    /// arms its "Remove anyway". For a test.
    #[cfg(test)]
    pub fn worktree_menu_was_refused(&self) -> bool {
        matches!(self.tab_menu.mode, WorktreeMode::Removing { refused, .. } if refused)
    }

    /// Whether the menu is making a worktree. For a test.
    pub fn worktree_menu_is_creating(&self) -> bool {
        self.tab_menu.mode == WorktreeMode::Creating
    }

    /// Whether the creator's branch field has the keyboard: what that field,
    /// which `crook/worktrees` owns, answers "is the keyboard mine" with.
    pub fn worktree_branch_has_keys(&self) -> bool {
        self.worktree_menu_is_creating() && self.tab_menu.field == CreatorField::Branch
    }

    /// Whether the creator's prompt field has the keyboard, which it can only
    /// have while it is drawn. The prompt field's answer, as the one above is
    /// the branch field's.
    pub fn worktree_prompt_has_keys(&self) -> bool {
        self.worktree_agents_have_keys() && self.tab_menu.asks_for_a_prompt()
    }

    /// Whether the creator's arrows walk its agents — with the letters going
    /// to the prompt where one is asked for, and nowhere where none is. For a
    /// test.
    pub fn worktree_agents_have_keys(&self) -> bool {
        self.worktree_menu_is_creating() && self.tab_menu.field == CreatorField::Agent
    }

    /// The agents the creator offers, as their command names, in its order.
    /// For a test.
    #[cfg(test)]
    pub fn worktree_agents(&self) -> Vec<&'static str> {
        self.tab_menu
            .agents
            .iter()
            .map(|installed| installed.agent)
            .collect()
    }

    /// Which of them is picked while the creator is up — `None` for "Shell
    /// only", and for a creator that is not up. For a test.
    #[cfg(test)]
    pub fn worktree_agent(&self) -> Option<&'static str> {
        self.worktree_menu_is_creating()
            .then(|| self.tab_menu.picked_agent())
            .flatten()
    }

    /// The field a new worktree's branch is typed into.
    ///
    /// It belongs to `crook/worktrees` rather than to this struct, so it is
    /// `None` when that plugin is switched off — which is also when nothing
    /// can reach the popup that draws it.
    pub(super) fn worktree_branch(&self) -> Option<&TextInput> {
        self.host.field(crate::plugins::worktrees::BRANCH_FIELD)
    }

    /// The field the agent's prompt is typed into, which belongs to
    /// `crook/worktrees` for the branch field's reason.
    pub(super) fn worktree_prompt(&self) -> Option<&TextInput> {
        self.host.field(crate::plugins::worktrees::PROMPT_FIELD)
    }

    /// The plugins, and the slots and actions they registered.
    /// Runs a plugin's named action.
    ///
    /// The registry is cloned out of the host before the handler is called,
    /// because the handler takes `&mut Workspace` and the host is a field of
    /// it. What the handler sees is the workspace after everything the
    /// keystroke or the click did to it, which is the same thing every arm of
    /// `handle_action` sees.
    ///
    /// An id whose plugin has been disabled resolves to nothing and this does
    /// nothing — see [`ActionId`].
    /// Switches one plugin off, or back on, and remembers the answer.
    ///
    /// Both halves matter. The host is changed now, so the next frame is drawn
    /// without whatever the plugin was contributing — or with it — and the
    /// settings file is written, so the answer survives a restart. A switch
    /// that only did the first would be a switch that lies the next time the
    /// window opens.
    pub fn toggle_plugin(&mut self, plugin: &PluginId, ctx: &mut ViewContext<Self>) {
        let turning_off = self.plugin_is_on(plugin);
        self.settings
            .set_plugin_disabled(plugin.as_str(), turning_off);
        self.save_settings(ctx);

        if turning_off {
            self.host.unload(plugin);
        } else {
            self.host.enable(plugin, ctx);
        }
        // A plugin's surface may have been what was holding the keyboard.
        self.sync_input_keys();
        ctx.notify();
    }

    /// What the switch on a plugin's card shows, and what a press on it
    /// turns off.
    ///
    /// Running, or enabled and refused: a plugin that was asked to build and
    /// could not is still *on* as far as the setting goes, and a switch that
    /// showed it off — while the line above said "did not load" — would be
    /// a switch a person flips to no effect. Off is what nobody asked to
    /// run: switched off in the settings, or withdrawn by the registry, whose
    /// switch is dead anyway.
    pub(crate) fn plugin_is_on(&self, plugin: &PluginId) -> bool {
        self.host.is_loaded(plugin)
            || (self.host.is_refused(plugin)
                && !self
                    .settings
                    .disabled_plugins()
                    .iter()
                    .any(|name| name == plugin.as_str()))
    }

    /// Records what one plugin is allowed to do, and remembers the answer.
    ///
    /// The whole list every time, because that is what was answered: allowing
    /// a plugin that now wants a second host is allowing both, and revoking is
    /// this with nothing in it. What is written down is one key per host and
    /// per path rather than a yes, which is what lets the Plugins page tell a
    /// person that a new version is asking for more than they agreed to.
    ///
    /// Unlike the switch above it, nothing here reaches the host: a plugin
    /// reads its grant once, as it is built, so that no request is answered
    /// against one answer while the frame around it was drawn against another.
    /// The card says so under the list rather than leaving somebody to work
    /// out why nothing happened.
    pub fn set_plugin_granted(
        &mut self,
        plugin: &PluginId,
        keys: Vec<String>,
        ctx: &mut ViewContext<Self>,
    ) {
        self.settings.set_granted(plugin.as_str(), keys.clone());
        self.save_settings(ctx);

        // Told to the host as well as written down, and then the plugin is
        // built again — because a plugin reads its grant once, while building,
        // and a permission that only took effect on the next launch would be a
        // permission a person presses and watches do nothing. Off and on again
        // is what the switch beside it already does, and it is correct for the
        // same reason: a plugin that was off saw nothing happen while it was
        // off, so there is no state it could have been holding.
        self.host.set_granted(plugin, keys);
        if self.host.is_loaded(plugin) {
            self.host.unload(plugin);
            self.host.enable(plugin, ctx);
            self.sync_input_keys();
        }
        ctx.notify();
    }

    /// Installs a module the store downloaded, and runs it here and now.
    ///
    /// Checked before it is written and written before it is run, in that
    /// order and for the reasons `plugins::wasm::install` gives: the bytes
    /// that were checked are the bytes that land, and a plugin that will not
    /// open is a refusal with a line in it rather than a file in the plugins
    /// directory that fails on every launch afterwards.
    ///
    /// Nothing is granted. A plugin that has just arrived may do exactly what
    /// one somebody copied in by hand may do, which is nothing, until its card
    /// is answered — installing is not agreeing, and the two are two presses
    /// on purpose.
    pub fn install_plugin(
        &mut self,
        bytes: &[u8],
        promised: impl FnOnce(&'static crook_plugin::Manifest) -> Result<(), String>,
        ctx: &mut ViewContext<Self>,
    ) -> Result<&'static crook_plugin::Manifest, String> {
        let plugin = crate::plugins::wasm::opened(bytes)?;
        let manifest = crate::plugin::Plugin::manifest(&plugin);

        // Not something that is already here in the binary. A registry row
        // naming `crook/tabs` would otherwise take the tab strip out of the
        // window and put a stranger's module where it was — the one thing a
        // store must never be able to do, and one comparison to refuse.
        self.refuse_a_builtin(manifest)?;
        self.refuse_an_answer(manifest)?;

        // What the module says about itself against what the list that
        // offered it said, before a byte is written. An index is a mirror and
        // never the authority — a row promising one capability and a module
        // asking for another is the one thing a store must not install, and
        // it is also the only check anybody has on the index being what it
        // says it is.
        promised(manifest)?;

        let root = self
            .plugins_directory
            .as_deref()
            .ok_or_else(|| String::from("this machine has no data directory to install into"))?;
        crate::plugins::wasm::write(root, bytes, manifest)?;
        self.installed.insert(manifest.id.to_string());
        self.run_module(plugin, ctx)
    }

    /// Runs a module without installing it: the plugin somebody is *writing*.
    ///
    /// Everything [`Self::install_plugin`] does except the writing, because
    /// there is nothing to write — the file is wherever `cargo build` put it,
    /// and the whole point of `--dev-plugin` is that the next build is the
    /// next version with no copy in between.
    pub fn run_dev_plugin(
        &mut self,
        bytes: &[u8],
        ctx: &mut ViewContext<Self>,
    ) -> Result<&'static crook_plugin::Manifest, String> {
        let plugin = crate::plugins::wasm::opened(bytes)?;
        let manifest = crate::plugin::Plugin::manifest(&plugin);
        self.refuse_a_builtin(manifest)?;
        self.refuse_an_answer(manifest)?;
        self.run_module(plugin, ctx)
    }

    /// A module that is not one of Crook's own, or the reason it is not
    /// allowed to be.
    fn refuse_a_builtin(&self, manifest: &'static crook_plugin::Manifest) -> Result<(), String> {
        let taken = self
            .host
            .available()
            .iter()
            .find(|carried| carried.id == manifest.id)
            .is_some_and(|carried| carried.tier == crook_plugin::Tier::Native);

        match taken {
            true => Err(format!(
                "{} is one of Crook's own, and a plugin cannot replace it",
                manifest.id
            )),
            false => Ok(()),
        }
    }

    /// A module that asks to run nothing a person answers, or the reason it
    /// cannot be carried.
    ///
    /// The host refuses such a run when a guest asks for it, whatever the
    /// grant says; this keeps the card from ever asking. A module that
    /// wants `run:crook/plugins/allow` would otherwise be installed and
    /// listed with "Use Crook's own crook/plugins/allow" and an Allow button
    /// under it, for a thing no answer could ever let it do.
    fn refuse_an_answer(&self, manifest: &'static crook_plugin::Manifest) -> Result<(), String> {
        let answer = manifest
            .capabilities
            .iter()
            .filter_map(|capability| match capability {
                crook_plugin_api::Capability::RunCommands(names) => Some(names),
                _ => None,
            })
            .flatten()
            .find(|name| {
                ActionName::parse(name).is_ok_and(|name| self.host.answered_by_a_person(&name))
            });

        match answer {
            Some(name) => Err(format!(
                "it asks to run {name}, which is answered by a person, on the card, and never \
                 by a plugin"
            )),
            None => Ok(()),
        }
    }

    /// Carries a module into the window that is open, and says whether it ran.
    fn run_module(
        &mut self,
        plugin: crate::plugins::wasm::WasmPlugin,
        ctx: &mut ViewContext<Self>,
    ) -> Result<&'static crook_plugin::Manifest, String> {
        let manifest = crate::plugin::Plugin::manifest(&plugin);

        // Carried and run, unless this is a plugin somebody switched off:
        // installing a new version of one that is off is an *update*, and an
        // update that turned it back on would undo a decision nobody
        // revisited.
        let run = !self
            .settings
            .disabled_plugins()
            .iter()
            .any(|off| off == manifest.id.as_str());
        self.host.carry(Box::new(plugin), run, ctx);
        // The version that was withdrawn is not the version that just landed,
        // and the card has to stop saying it is. What the new one's standing
        // is comes from the index the store holds, through `withdrew`.
        self.withdrawn.remove(manifest.id.as_str());
        self.sync_input_keys();
        ctx.notify();

        // A module that will not *build* is carried and not running, and the
        // difference matters to whoever asked for it: the row is on the page,
        // the file is wherever it was, and the reason belongs in the answer
        // rather than only on a card they would have to go and find.
        match run && !self.host.is_loaded(&manifest.id) {
            true => Err(format!(
                "{} did not start: {}",
                manifest.id,
                self.host
                    .refused()
                    .iter()
                    .find(|(id, _)| *id == manifest.id)
                    .map(|(_, why)| why.clone())
                    .unwrap_or_else(|| String::from("it registered nothing"))
            )),
            false => Ok(manifest),
        }
    }

    /// Stops a plugin running, without recording that anybody chose to.
    ///
    /// What a withdrawal is: the registry said so rather than the person, so
    /// nothing is written to `disabled_plugins` — which is their answer and
    /// not a registry's — and the card says which of the two it was.
    pub fn disable_plugin(&mut self, plugin: &PluginId, ctx: &mut ViewContext<Self>) {
        self.host.unload(plugin);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes a plugin out of the window without touching a file.
    ///
    /// What `--dev-plugin` needs when the module it is watching renames
    /// itself: the plugin that was there is not the plugin that arrived, and
    /// `carry` replaces by id, so the old one would stay loaded and drawing
    /// under a name its source no longer has. Nothing is uninstalled — there
    /// is nothing installed — and the grant goes with it for the reason
    /// `Host::forget` gives.
    ///
    /// The grant goes from the settings as well as from the host. The host's
    /// copy is what the running plugin is held to and the settings' is what
    /// its card reads and the next launch starts from: gone from the first
    /// alone, a plugin renamed and renamed back had a card saying "Allowed"
    /// over a plugin refused everything, and the next launch handed the grant
    /// back with nobody having answered for it again.
    pub fn forget_plugin(&mut self, plugin: &PluginId, ctx: &mut ViewContext<Self>) {
        self.settings.set_granted(plugin.as_str(), Vec::new());
        self.save_settings(ctx);
        self.host.forget(plugin, ctx);
        self.withdrawn.remove(plugin.as_str());
        self.sync_input_keys();
        ctx.notify();
    }

    /// Records what the registry now says about a plugin's version.
    ///
    /// The store's to say, because the store is what holds the index: a
    /// version installed *out* of a yank is not withdrawn any more, and one
    /// installed into one is.
    pub fn withdrew(&mut self, plugin: &PluginId, why: Option<String>) {
        match why {
            Some(why) => self.withdrawn.insert(plugin.as_str().to_owned(), why),
            None => self.withdrawn.remove(plugin.as_str()),
        };
    }

    /// Takes a plugin off this machine, along with what it was allowed to do.
    ///
    /// The window's half of `--uninstall-plugin`, and the one that has no race
    /// in it: the settings this writes are the settings this window is holding,
    /// rather than a file it will overwrite from memory the next time anything
    /// saves.
    pub fn remove_plugin(
        &mut self,
        plugin: &PluginId,
        ctx: &mut ViewContext<Self>,
    ) -> Result<(), String> {
        let root = self
            .plugins_directory
            .as_deref()
            .ok_or_else(|| String::from("this machine has no data directory to uninstall from"))?;
        crate::plugins::wasm::uninstall_from(root, plugin)?;
        self.installed.remove(plugin.as_str());

        // Forgotten rather than kept, which is the difference between a plugin
        // that is missing and one that was removed: a plugin can fail to load
        // for a morning, and somebody who took one off this machine is saying
        // they are done with it. A reinstall a year later asks again.
        self.settings.set_granted(plugin.as_str(), Vec::new());
        self.settings.set_plugin_disabled(plugin.as_str(), false);
        self.save_settings(ctx);

        self.host.forget(plugin, ctx);
        self.sync_input_keys();
        ctx.notify();
        Ok(())
    }

    /// Why the registry took this plugin's version back, if it did.
    ///
    /// A withdrawn plugin is carried and not built, which is what being
    /// switched off means — so the row stays on the Plugins page and the card
    /// can say what happened, rather than the plugin disappearing on the
    /// launch after a yank with a line in a log nobody reads.
    pub fn withdrawn(&self, plugin: &PluginId) -> Option<&str> {
        self.withdrawn.get(plugin.as_str()).map(String::as_str)
    }

    /// What the registry offers and what the store is doing, as last heard.
    pub fn heard(&self) -> &Heard {
        &self.heard
    }

    /// Takes what the store now says, for every surface that is not the
    /// store.
    ///
    /// The store's to call, after a look, a download starting or landing,
    /// and anything else that changes its answer: the Plugins page draws from
    /// this and from nothing else the store holds.
    pub fn hear(&mut self, heard: Heard) {
        self.heard = heard;
    }

    /// Whether this plugin is on this machine as a file.
    ///
    /// Asked of what the window was told rather than of the manifest's tier,
    /// because a sandboxed plugin is not always installed: the one somebody
    /// is writing runs from wherever `cargo build` put it, and a Remove that
    /// deleted a directory it was never in would delete nothing and say it
    /// had. See [`installed`](Self::installed) for why it is not asked of
    /// the directory either.
    pub fn is_installed(&self, plugin: &PluginId) -> bool {
        self.installed.contains(plugin.as_str())
    }

    /// Every installed plugin the registry is ahead of, with the release to
    /// fetch for each.
    ///
    /// Only the ones installed as files: a native plugin is never in a
    /// registry, and a module being run from where it was built is not one an
    /// update could be written over.
    pub fn updates(&self) -> Vec<(PluginId, Release)> {
        let installed: Vec<(&PluginId, &str, bool)> = self
            .host
            .available()
            .iter()
            .filter(|manifest| manifest.tier == crook_plugin::Tier::Wasm)
            .filter(|manifest| self.is_installed(&manifest.id))
            .map(|manifest| {
                (
                    &manifest.id,
                    manifest.version,
                    self.withdrawn(&manifest.id).is_some(),
                )
            })
            .collect();
        index::updates(&self.heard, installed)
    }

    /// Something for an action to be about, as something a button can carry.
    ///
    /// Interned: the same text is the same subject however many frames ask,
    /// and the list only grows. See [`Subject`].
    pub fn subject(&self, text: &str) -> Subject {
        self.subjects.borrow_mut().intern(text)
    }

    /// `name`, run about `about` — or `None`, for a control drawn dead,
    /// while nothing answers to the name.
    ///
    /// The one way a control learns to carry [`WorkspaceAction::RunAbout`],
    /// as `Command` is the one way it learns to be pressed: a row of the
    /// Plugins list, a row of the Store, and every button on either card
    /// are built from this.
    pub fn run_about(&self, name: &ActionName, about: &str) -> Option<WorkspaceAction> {
        self.host
            .action(name)
            .map(|id| WorkspaceAction::RunAbout(id, self.subject(about)))
    }

    pub fn run_action(&mut self, id: ActionId, ctx: &mut ViewContext<Self>) {
        let Some(name) = self.host.action_name(id).cloned() else {
            // Spent all the same: see below.
            self.host.said();
            return;
        };

        // An action run out of a block's menu is *about* that block, and this
        // is the one moment its output is worth copying: somebody has pressed
        // an entry. See [`Host::set_pressed_output`] for why it is written
        // here rather than while the menu was merely open, and why nothing
        // clears it afterwards.
        if self.block_menu.is_open() {
            self.host.set_pressed_output(self.pressed_output(ctx));
        }

        let actions = self.host.actions().clone();
        actions.with(&name, |handler| handler(self, ctx));

        // Whatever was said for this action is spent whether or not the
        // handler read it. Said and left, it was handed to the next action
        // that does read one — a chord on the palette opened it holding a
        // plugin's text, and a chord bound to an action that is about a
        // plugin would have acted on whichever plugin a `Request::Run` named
        // to a command that ignores its argument. One press, one thing said,
        // one action, and then nothing.
        self.host.said();

        // A menu entry acts once, whoever contributed it: Crook's own close
        // the menu on their way out, and a plugin's would otherwise leave it
        // up over the block it had just acted on.
        self.close_block_menu(ctx);
    }

    /// Runs `id` because the panel it takes down was dismissed, which is not
    /// a press of anything its plugin drew. See
    /// [`Host::is_a_dismissal`](crate::plugin::Host::is_a_dismissal).
    pub fn run_dismissal(&mut self, id: ActionId, ctx: &mut ViewContext<Self>) {
        let was = self.host.set_dismissing(true);
        self.run_action(id, ctx);
        self.host.set_dismissing(was);
    }

    /// What the block the menu is open on printed, as a copy of it would read.
    ///
    /// `None` for a block whose shell never said where its output began, which
    /// is the same answer the "Copy output" row gives by being drawn as one
    /// that cannot be pressed.
    fn pressed_output(&self, app: &AppContext) -> Option<String> {
        let (pane, block) = self.block_menu.on?;
        let from = self.block_menu.output_from?;
        let text = self.block_rows_text(pane, block, from, app)?;
        Some(text.trim_end().to_owned())
    }

    /// Every chord in force, for the page that prints them.
    pub(crate) fn keybindings(&self) -> &Keybindings {
        &self.keybindings
    }

    /// The window's name cards. See [`tooltip`](super::tooltip).
    pub(super) fn tips(&self) -> &Tips {
        &self.tips
    }

    /// The card that names one icon-only control: `label`, then the chord
    /// that runs `command` when one does.
    ///
    /// The chord is looked up on the frame the card is built, as the block
    /// menu's are, so a key recorded on the Keyboard Shortcuts page is on the
    /// card the next time it comes up.
    pub(super) fn named(&self, key: TipKey, label: &str, command: Option<&str>) -> Named {
        Named {
            tips: self.tips.clone(),
            key,
            tip: self.tip(label, command),
        }
    }

    /// What a card says, without the control it names: for a control the
    /// frame paints rather than builds. See [`Self::named`].
    pub(super) fn tip(&self, label: &str, command: Option<&str>) -> Tip {
        let chord = command.and_then(|command| super::block_menu::chord_for(self, command));
        Tip::new(label, chord, self.fonts().ui)
    }

    /// The same, with a chord that is a control's own rather than a
    /// keybinding — the find bar's — or none.
    pub(super) fn named_with(&self, key: TipKey, label: &str, chord: Option<String>) -> Named {
        Named {
            tips: self.tips.clone(),
            key,
            tip: Tip::new(label, chord, self.fonts().ui),
        }
    }

    /// Keeps the card on every control called `control` up, the way
    /// `--tooltip` does.
    pub fn pin_tooltip(&mut self, control: String, ctx: &mut ViewContext<Self>) {
        self.tips.pin(control);
        ctx.notify();
    }

    /// Replaces them, which is what re-reading `keybindings.json` does.
    ///
    /// The rules a plugin asked for are put back afterwards, because they are
    /// not in the file and a reload that dropped them would take the palette's
    /// chord away. [`Self::watch_keybindings`] is the caller, while the
    /// settings are showing: "you changed the file, here it is".
    ///
    /// It repaints, and that is not housekeeping: a menu row and a palette row
    /// each print the chord that reaches them, read live from this table, so a
    /// reload that did not notify would leave every one of them printing the
    /// chord that used to be there.
    pub fn set_keybindings(&mut self, mut keybindings: Keybindings, ctx: &mut ViewContext<Self>) {
        keybindings.set_plugin_rules(self.host.suggested_rules());
        self.keybindings = keybindings;
        // Bindings read afresh are what the file says: edits made on the ones
        // before are the file's now, or were never going to be.
        self.unwritten_keybindings = None;
        self.keybindings_epoch += 1;
        self.pending_keys.borrow_mut().clear();
        ctx.notify();
    }

    /// Re-reads `keybindings.json` while the settings are showing, so that a
    /// file edited beside Crook is the file in force.
    ///
    /// The themes' arrangement, for the same reason: no watcher, no channel,
    /// and nothing running while nobody is looking — the chain stops the
    /// moment the section is left and starts again when it is opened. The
    /// Keyboard Shortcuts page names the file and says the chords come from
    /// it; a person who edits it there and looks back at the page should see
    /// the edit, and the chord should reach what they bound it to.
    ///
    /// What is read is adopted only when it differs, and only while no save
    /// of the page's own is on its way to disk: a file read between an edit
    /// and its write is the file from before the edit.
    fn watch_keybindings(&mut self, ctx: &mut ViewContext<Self>) {
        // The file the chords in force came from, which a run with no
        // configuration directory has none of — and then nothing to watch.
        let Some(path) = self.keybindings.path().map(Path::to_path_buf) else {
            self.watching_keybindings = false;
            return;
        };
        if !self.settings_are_showing() {
            self.watching_keybindings = false;
            return;
        }
        self.watching_keybindings = true;

        let reading = ctx.background().spawn(async move {
            std::thread::sleep(KEYBINDINGS_POLL);
            Keybindings::load(path)
        });
        ctx.spawn(reading, |workspace, keybindings, ctx| {
            workspace.adopt_keybindings(keybindings, ctx);
            workspace.watch_keybindings(ctx);
        })
        .detach();
    }

    /// Whether the sidebar is showing the settings, which is when the file
    /// behind them is watched.
    fn settings_are_showing(&self) -> bool {
        self.showing_section().is_some()
            && self.showing_section() == self.host.sidebar_section_id(SETTINGS_SECTION)
    }

    /// Takes a freshly read `keybindings.json`, if the settings are still
    /// showing, it says something new, and nothing of the page's own is still
    /// being written.
    ///
    /// The first check is the one the poll is gated on, asked again here
    /// because the read was started a tick ago: a section left in between
    /// is a file nobody is looking at, and the chain ends rather than adopt
    /// what it happened to read on the way out.
    fn adopt_keybindings(&mut self, mut keybindings: Keybindings, ctx: &mut ViewContext<Self>) {
        // Nor while an edit is still to be written — refused, or waiting for
        // another Crook's lock: the file read is the file without it, and
        // taking it would drop the edit.
        if !self.settings_are_showing() || !self.keybinding_saves.is_settled() {
            return;
        }
        keybindings.set_plugin_rules(self.host.suggested_rules());
        if self.unwritten_keybindings.is_some() {
            // A save that failed for a reason other than the lock — a file
            // that is not a list of bindings, a folder that cannot be written
            // — is tried again when the file changes: the person may have
            // just put right whatever stopped it. The page says why it is
            // not being saved until then.
            if self.keybindings_tried_over.as_ref() != Some(&keybindings) {
                self.keybindings_tried_over = Some(keybindings);
                self.save_keybindings(None, ctx);
            }
            return;
        }
        if keybindings == self.keybindings {
            return;
        }
        log::info!("keybindings.json changed; the chords in it are in force");
        self.set_keybindings(keybindings, ctx);
    }

    /// What the window is doing, as the keys a `when` clause may name.
    ///
    /// Built fresh for every keystroke: each of these is a question about the
    /// state the key arrived in. The set is small on purpose — every key here
    /// is one a person can write a clause against, and one that is wrong or
    /// stale is worse than one that does not exist.
    pub(crate) fn key_context(&self) -> Context {
        Context::new()
            .with_word(
                "platform",
                match Platform::current() {
                    Platform::Mac => "mac",
                    Platform::Other => "other",
                },
            )
            .with("isMac", Platform::current() == Platform::Mac)
            .with("paneFocused", self.tabs.focused_pane_id().is_some())
            .with("settingsFocused", self.is_settings_page_open())
            .with("searchFocused", self.search_takes_keys())
            .with("panelOpen", self.panel.open)
            .with("surfaceVisible", self.host.a_surface_is_up())
            .with("chordPending", !self.pending_keys.borrow().is_empty())
            // The tab in front of a person is showing more than one pane, so
            // the pane commands have somewhere to go. `paneFocused` above does
            // not answer this — it is true for every window that has a tab.
            .with(
                "paneSplit",
                self.tabs.active().is_some_and(|tab| tab.panes().is_split()),
            )
            // The keyboard has stepped off the prompt onto a block, which is
            // what every command about *the* block needs to be in force.
            .with("blockSelected", self.selected_block().is_some())
            // The three popups. Each of them owns keys of its own while it is
            // up, and a chord that would fight one has to be able to say so.
            .with("findOpen", self.find_takes_keys())
            .with("tabMenuOpen", self.tab_context_menu.is_open())
            .with("blockMenuOpen", self.block_menu.is_open())
            .with("worktreeMenuOpen", self.tab_menu.is_open())
            .with("optionsMenuOpen", self.menu.open)
            .with("askCardOpen", self.ask_card.is_some())
    }

    /// The block the keyboard is standing on in the focused pane, if it has
    /// stepped off the prompt.
    fn selected_block(&self) -> Option<BlockId> {
        let pane = self.tabs.focused_pane_id()?;
        self.pane_blocks(pane)?.selected()
    }

    /// The plugins, and everything they registered.
    ///
    /// `pub` because a plugin's contribution is handed `&Workspace` and the
    /// registries are what it was contributing to — a palette that could not
    /// ask what commands exist is a palette with a hard-coded list.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// The worktree menu, which is one entry of a tab's context menu.
    pub(super) fn tab_menu(&self) -> &TabMenuState {
        &self.tab_menu
    }

    /// The context menu a tab's secondary press opens.
    pub(crate) fn tab_context_menu(&self) -> &TabContextMenuState {
        &self.tab_context_menu
    }

    /// Whether the worktree list is showing inside that menu.
    ///
    /// Asked by the plugin whose entry opens it, for two things it cannot see
    /// from its own side of the boundary: whether to light its row, and
    /// whether it has a row at all. The second matters more than it looks.
    /// That entry is drawn only inside a repository, and what says so is a
    /// model the background pool fills in — so a frame that has the list open
    /// and has not yet been told about the repository would draw a submenu
    /// hanging off nothing. A row whose submenu is up is a row, whatever git
    /// has got round to saying.
    pub(crate) fn worktree_menu_is_open(&self) -> bool {
        self.tab_menu.is_open()
    }

    /// What a tab's menu is about: the tab, and the pane whose row was pressed.
    ///
    /// With no menu up it is the active tab and its focused pane, which is
    /// what makes one handler serve both a menu entry and the palette row that
    /// runs the same command — see [`crate::plugins::tabs`]. `None` only where
    /// there is no tab at all, which is a window on its way out.
    pub(crate) fn menu_target(&self) -> Option<(TabId, PaneId)> {
        if let (Some(tab), Some(pane)) = (self.tab_context_menu.tab, self.tab_context_menu.pane) {
            return Some((tab, pane));
        }
        let tab = self.tabs.active()?;
        Some((tab.id(), tab.panes().focused_id()))
    }

    /// What the pane that menu is about calls itself.
    pub(crate) fn menu_pane_title(&self) -> Option<String> {
        let (tab, pane) = self.menu_target()?;
        let title = self.tabs.get(tab)?.panes().get(pane)?.title();
        (!title.is_empty()).then(|| title.to_owned())
    }

    /// The pull request that pane's agent said its work is, if it has said.
    pub(crate) fn menu_pane_pull_request(&self) -> Option<(PaneId, &PullRequest)> {
        let (tab, pane) = self.menu_target()?;
        let pull_request = self
            .tabs
            .get(tab)?
            .panes()
            .get(pane)?
            .session()
            .pull_request
            .as_ref()?;
        Some((pane, pull_request))
    }

    /// Where that pane's shell last said it was working.
    pub(crate) fn menu_pane_directory(&self) -> Option<PathBuf> {
        let (tab, pane) = self.menu_target()?;
        self.tabs
            .get(tab)?
            .panes()
            .get(pane)?
            .session()
            .working_directory
            .clone()
    }

    /// The head checked out where that pane is, as the row prints it, if git
    /// has said.
    ///
    /// What "Copy git branch" copies — the block menu's copies the same label,
    /// a detached head's short sha included. It is a map lookup on a model the
    /// background pool fills in — see [`git_facts`](Self::git_facts) — and is
    /// asked on the render path for that reason.
    pub(crate) fn menu_pane_branch(&self, app: &AppContext) -> Option<String> {
        let (tab, pane) = self.menu_target()?;
        let session = self.tabs.get(tab)?.panes().get(pane)?.session();
        let head = self.git_facts(session, app)?.branch.as_ref()?;
        Some(head.label().to_owned())
    }

    /// Whether that pane sits in a git repository with a branch checked out.
    ///
    /// The question `crook/worktrees` asks to decide whether it has a row to
    /// contribute at all.
    pub(crate) fn menu_tab_is_in_a_repository(&self, app: &AppContext) -> bool {
        self.menu_pane_branch(app).is_some()
    }

    /// Whether that pane is inside a checkout Crook made: somewhere under
    /// the store it makes them in, and not the store itself.
    ///
    /// The question `crook/worktrees` asks before offering Finish and Discard.
    /// A path and nothing else, because it is asked on the render path; the
    /// question the entries open looks at the checkout properly, and says so
    /// if this was wrong.
    pub(crate) fn menu_pane_is_in_a_crook_checkout(&self) -> bool {
        let (Some(directory), Some(store)) = (
            self.menu_pane_directory(),
            self.worktrees_directory.as_deref(),
        ) else {
            return false;
        };
        directory.starts_with(store) && directory != store
    }

    /// Which question about a task the worktree menu is asking —
    /// `Some(false)` for Finish, `Some(true)` for Discard — or `None` when it
    /// is asking neither, or is not up.
    ///
    /// Asked by the entries that open those questions, to light the row
    /// whose question is showing and not the list's.
    pub(crate) fn worktree_menu_task(&self) -> Option<bool> {
        match self.tab_menu.mode {
            WorktreeMode::Finishing { discard, .. } if self.tab_menu.is_open() => Some(discard),
            _ => None,
        }
    }

    /// Every pane in the window, with the directory it is in.
    ///
    /// Every pane rather than every tab's focused one, and that is what makes
    /// "this checkout is already open" a true answer: a worktree opened from a
    /// tab lands in a tab *beside* the one that asked for it, folded under the
    /// same heading, and a tab of its own can be split like any other. Asking
    /// the focused panes only would offer to remove a checkout an agent is
    /// working in, and would open a second agent on it a moment later.
    pub(super) fn pane_directories(&self) -> Vec<(PaneId, PathBuf)> {
        self.tabs
            .panes()
            .filter_map(|(_, pane)| Some((pane.id(), pane.session().working_directory.clone()?)))
            .collect()
    }

    /// Whether any pane in the window is working in `checkout` or anywhere
    /// under it.
    ///
    /// The question asked before Crook takes its own lock off a checkout as a
    /// pane leaves one this window locked, under each spelling the lock knows.
    /// A plain prefix rather than
    /// [`tab_menu::holding`](super::tab_menu::holding)'s longest match,
    /// because this needs no listing to answer and it errs the right way: a
    /// pane in a checkout nested inside this one counts as being in this one
    /// too, and all that costs is a lock left standing that the menu
    /// recognises as Crook's own anyway. A removal asks something wider, with
    /// links resolved, off the frame: see [`remove_unless_in_use`].
    pub(super) fn a_pane_is_in(&self, checkout: &Path) -> bool {
        self.tabs.panes().any(|(_, pane)| {
            pane.session()
                .working_directory
                .as_deref()
                .is_some_and(|directory| directory.starts_with(checkout))
        })
    }

    /// The locks this window has taken and not yet taken off.
    ///
    /// Handed out so that the window's delegate can take off the ones still
    /// held as the event loop stops, which is a moment the workspace is never
    /// told about: see [`HeldLocks::release_all`].
    pub fn held_locks(&self) -> HeldLocks {
        self.held.clone()
    }

    /// Takes the lock off each checkout this window made and locked that no
    /// pane is working in any more.
    ///
    /// Asked after anything that can take a pane out of one — the strip
    /// moving, which is every pane that closes, and a pane's directory
    /// changing, which is a shell that `cd`ed out — and it costs nothing then
    /// unless the window holds a lock, which it almost never does. Only the
    /// locks this window took: a checkout another Crook window made is locked
    /// with the same prefix, and its agent is still in there whatever this
    /// window's panes do.
    ///
    /// Asked here, where the panes are, and answered on the background pool,
    /// where [`release`](crate::git::worktree::release) reads whose the lock is
    /// again rather than trusting that it is still this window's.
    fn release_vacated(&mut self, ctx: &mut ViewContext<Self>) {
        if self.held.is_empty() {
            return;
        }
        let vacated = self.held.start_releasing(|lock| {
            !lock
                .spellings()
                .into_iter()
                .any(|checkout| self.a_pane_is_in(checkout))
        });

        for lock in vacated {
            let releasing = ctx.background().spawn({
                let lock = lock.clone();
                async move { crate::git::worktree::release(&lock.repository, &lock.checkout) }
            });
            // Nothing on screen waits for this, so nothing is told but the
            // list of what the window still holds.
            ctx.spawn(releasing, move |workspace, released, _| {
                if let Err(problem) = released {
                    log::warn!("could not unlock {}: {problem}", lock.checkout.display());
                }
                workspace.held.released(&lock.checkout);
            })
            .detach();
        }
    }

    /// Whether any popup is up.
    ///
    /// One question, asked in five places, because the answer is what decides
    /// whether a pane has the keyboard, whether a hover card may open, whether
    /// a caret blinks and whether the grid takes a key. Two popups are never
    /// up at once — opening either closes the other — and the reason is not
    /// tidiness: a modal underlay covers only the layers painted *before* it,
    /// so the second one's popup would float above the first one's underlay
    /// while the first one's underlay swallowed the press meant to dismiss it.
    ///
    /// **A plugin's surface counts as one.** It is the same statement about
    /// the same thing — something is up over the window and the keyboard
    /// belongs to it — and leaving it out is how a picker with a field in it
    /// ends up sharing the letters somebody types with the program on the
    /// alternate screen underneath. So does the question a close asks, for
    /// the same reason and one more: the shell under it is one of the things
    /// it is asking whether to end.
    pub(super) fn a_popup_is_open(&self) -> bool {
        self.menu.open
            || self.tab_menu.is_open()
            || self.tab_context_menu.is_open()
            || self.block_menu.is_open()
            || self.host.a_surface_is_up()
            || self.closing.is_some()
            || self.ask_card.is_some()
            || self.ask_list.is_some()
    }

    /// Whether the question a close asks before it ends working agents is
    /// up, for a test outside the workspace that must not have put it up.
    ///
    /// Unix only, as the socket tests that ask are.
    #[cfg(all(test, unix))]
    pub(crate) fn closing_question_is_up(&self) -> bool {
        self.closing.is_some()
    }

    /// The question a close is waiting on, if one is.
    pub(super) fn closing_question(&self) -> Option<&Question> {
        self.closing.as_ref()
    }

    /// The card an agent's question is answered on, while it is up.
    pub(super) fn ask_card(&self) -> Option<&AskCard> {
        self.ask_card.as_ref()
    }

    /// The list of every question the window holds, while it is up, under
    /// the card it opened or by itself.
    pub(super) fn ask_list(&self) -> Option<&AskList> {
        self.ask_list.as_ref()
    }

    /// Lets the keyboard and the pointer reach the card's buttons, as a
    /// second of it lying still would, and draws it so.
    #[cfg(test)]
    pub(crate) fn settle_the_ask_card(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(card) = self.ask_card.as_mut() {
            card.settle();
            ctx.notify();
        }
    }

    /// Turns answering agents from Crook off without ending the questions
    /// held, which no switch does: what the press is checked against when
    /// nothing else stands in its way.
    #[cfg(test)]
    pub(crate) fn turn_answering_off_and_keep_the_questions(&mut self) {
        let mut general = self.general();
        general.answer_agents_from_crook = false;
        self.settings.set_general(general);
    }

    /// Says the card's command has been read to its end, for a window with
    /// no frame to lay it out in.
    #[cfg(all(test, unix))]
    pub(crate) fn read_the_ask_card_to_its_end(&self) {
        if let Some(card) = self.ask_card.as_ref() {
            card.read_to_its_end();
        }
    }

    /// Whether a pane holds a question its agent's hook is waiting on: what
    /// a row's "Answer…" is offered for.
    pub(crate) fn pane_is_asking(&self, pane: PaneId) -> bool {
        self.asks.in_pane(pane).is_some()
    }

    /// Puts up the card for the question the tab menu's row is asking, when
    /// a row's menu is up; else the list of every question the window holds,
    /// when it holds more than one, and the card for the one it holds when
    /// it holds one. What "Answer waiting agent", the header's "to answer"
    /// and a row's "Answer…" do; never what a question arriving does.
    ///
    /// With nothing held, the list all the same, with no rows: a chord that
    /// did nothing read as one that did not work, and the person pressing it
    /// is often looking at an agent that is waiting. The list says why
    /// nothing is there to answer — see [`Self::asked_without_a_question`] —
    /// and how the last questions ended.
    pub(crate) fn answer_waiting_agent(&mut self, ctx: &mut ViewContext<Self>) {
        let on_the_row = self
            .tab_context_menu
            .pane
            .and_then(|pane| self.asks.in_pane(pane))
            .map(|ask| ask.id);
        let held: Vec<_> = answer_list::rows(&self.asks)
            .into_iter()
            .map(|ask| ask.id)
            .collect();
        self.close_tab_context_menu(ctx);
        // Whichever face was up goes: what the gesture asked for is what is
        // shown, from its start.
        self.ask_list = None;
        match (on_the_row, held.as_slice()) {
            (Some(asked), _) | (None, &[asked]) => self.open_ask_card(asked, ctx),
            (None, _) => self.open_ask_list(ctx),
        }
    }

    /// The tabs whose Claude Code says, through Crook's own hooks, that it
    /// is waiting for a permission, while the window holds no question from
    /// it: what the list with no rows names, beside how to give the plugin
    /// the hook that asks.
    ///
    /// A hook's report, and not the title's: a pane whose Claude Code has no
    /// hooks at all says nothing of the plugin, and its `✳` is what any
    /// Claude Code draws. The notification's own words, since Codex reports
    /// its approvals through the same hooks and asks nothing in Crook, and
    /// Claude Code's other notification — waiting for a prompt — is no
    /// question. It is also what a subagent's request, and one under
    /// `claude -p`, look like, which ask nothing on purpose; so the list says
    /// what to do if the plugin is old, not that it is.
    pub(super) fn asked_without_a_question(&self) -> Vec<String> {
        let strip = &self.tabs;
        strip
            .panes()
            .filter(|(_, pane)| {
                let session = pane.session();
                matches!(session.source, StatusSource::Agent(_))
                    && session.status == AgentStatus::NeedsInput
                    && session
                        .message
                        .as_deref()
                        .is_some_and(|message| message.starts_with(CLAUDE_PERMISSION))
                    && self.asks.in_pane(pane.id()).is_none()
            })
            .filter_map(|(tab, _)| strip.get(tab).map(|tab| tab.name().to_owned()))
            .collect()
    }

    /// Puts up the list of every question the window holds, with the
    /// keyboard on its first row, in place of any card.
    ///
    /// Not over the close question, as the card is not; and the menus and
    /// plugin panels go, as for the card, since two popups are never up at
    /// once.
    fn open_ask_list(&mut self, ctx: &mut ViewContext<Self>) {
        if self.closing.is_some() {
            return;
        }
        self.close_menu();
        self.close_tab_context_menu(ctx);
        self.close_tab_menu(ctx);
        self.close_block_menu(ctx);
        self.host.take_panels_down();
        self.ask_card = None;
        self.ask_list = Some(AskList::new(&self.asks));
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes the list down. A card it opened is not touched: whoever takes
    /// the list down under one takes the card down too, or means to leave
    /// it up alone.
    fn close_ask_list(&mut self, ctx: &mut ViewContext<Self>) {
        if self.ask_list.take().is_some() {
            self.sync_input_keys();
            ctx.notify();
        }
    }

    /// Keeps the list's keyboard on the row it was on, or on the row after
    /// one whose question has ended, and closes the list once it has no row
    /// left — unless a card it opened is up over it, which says why its
    /// question ended, and the list closes when that card goes.
    ///
    /// Rows that came or went make the pointer wait, as the card's buttons
    /// do: the rows after one that ended have moved up under a still
    /// pointer, and a press aimed at one would open the next.
    fn follow_the_ask_list(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(list) = self.ask_list.as_ref() else {
            return;
        };
        let moved = list.follow(&self.asks);
        if self.ask_card.is_none() && self.asks.is_empty() && !list.has_had_nothing() {
            self.close_ask_list(ctx);
        } else if moved {
            self.hold_the_lists_pointer(ctx);
        }
    }

    /// Makes the list's rows wait out [`closing::SETTLE`] for the pointer
    /// from now, and starts the one wait that makes them live again, as
    /// [`Self::hold_the_pointer`] does for the card.
    fn hold_the_lists_pointer(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(list) = self.ask_list.as_ref() else {
            return;
        };
        let until = list.hold_the_pointer(Instant::now());
        Self::wake_at(until, ctx, move |workspace, ctx| {
            if let Some(list) = workspace.ask_list.as_ref()
                && list.free_the_pointer(until)
            {
                ctx.notify();
            }
        });
    }

    /// Runs `then` once, at `until`: one sleep on the pool, which comes home
    /// once. What lets every wait on the pointer end without a timer.
    fn wake_at(
        until: Instant,
        ctx: &mut ViewContext<Self>,
        then: impl FnOnce(&mut Self, &mut ViewContext<Self>) + 'static,
    ) {
        let waiting = ctx.background().spawn(async move {
            std::thread::sleep(until.saturating_duration_since(Instant::now()));
        });
        ctx.spawn(waiting, move |workspace, (), ctx| then(workspace, ctx))
            .detach();
    }

    /// Keeps the keys from whatever has the keyboard until it has been still
    /// for [`closing::SETTLE`]: what a gesture that hands the keyboard to a
    /// pane does after it, when the pane may be an agent's with its dialog
    /// up and Yes as its default.
    fn hold_the_keys(&self) {
        self.keys_held.set(Some(Instant::now() + closing::SETTLE));
    }

    /// The window's hold on the keys, which a pane's output shares so that
    /// a word an input method commits waits it out as a key does.
    pub(crate) fn key_hold(&self) -> &super::pane_output::KeyHold {
        &self.keys_held
    }

    /// Whether the keys are held now: what keeps a paste or a drop, which
    /// no key pressed brings, from the pane as the hold keeps a key. Asking
    /// restarts nothing.
    fn keys_are_held(&self) -> bool {
        self.keys_held.holds(Instant::now())
    }

    /// What the header's chip keeps from one frame to the next, for the
    /// plugin that draws it.
    pub(crate) fn header_chip(&self) -> &HeaderChip {
        &self.header_chip
    }

    /// Lets a press reach the header chip's halves, as a second of it lying
    /// still would.
    #[cfg(test)]
    pub(crate) fn settle_the_header_chip(&mut self, ctx: &mut ViewContext<Self>) {
        self.header_chip.settle();
        ctx.notify();
    }

    /// Lets the pointer reach the list's rows, as a second of them lying
    /// still would, and draws them so.
    #[cfg(test)]
    pub(crate) fn settle_the_ask_list(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(list) = self.ask_list.as_ref() {
            list.settle();
            ctx.notify();
        }
    }

    /// Puts up the card for question `asked`, while it is held.
    ///
    /// Not over the close question, which is about ending the agent that is
    /// asking and has to be answered first. Two popups are never up at once,
    /// so every menu and plugin panel goes, as for the close question.
    fn open_ask_card(&mut self, asked: crate::control::ask::AskId, ctx: &mut ViewContext<Self>) {
        if self.closing.is_some() {
            return;
        }
        let Some(ask) = self.asks.get(asked) else {
            return;
        };
        let card = AskCard::about(ask, Instant::now());
        self.close_menu();
        self.close_tab_context_menu(ctx);
        self.close_tab_menu(ctx);
        self.close_block_menu(ctx);
        self.host.take_panels_down();
        self.ask_card = Some(card);
        self.hold_the_pointer(ctx);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes the card down, and keeps the keys from what has the keyboard
    /// after it until the keyboard has been still for [`closing::SETTLE`].
    ///
    /// However it closed — Escape, Enter or Space on Not now, an answer
    /// sent, Go to tab — the key that closed it may be held down, and its
    /// repeats would go to the pane under it, which is as often as not the
    /// agent's own, with its dialog up and Yes as its default. Escape still
    /// closes the card at once; only what comes after it waits.
    ///
    /// A card opened from the list goes back to it, and never on to another
    /// card: the list opens nothing by itself, the keys kept from it are
    /// what keep a held Enter from opening the next, and its rows wait for
    /// the pointer as the card's buttons did — the list comes back where the
    /// card was, and the second press of a double click on Deny would open
    /// another question's card in the same place. A list with no question
    /// left closes.
    fn close_ask_card(&mut self, ctx: &mut ViewContext<Self>) {
        if self.ask_card.take().is_some() {
            self.hold_the_keys();
            self.follow_the_ask_list(ctx);
            self.hold_the_lists_pointer(ctx);
            self.sync_input_keys();
            ctx.notify();
        }
    }

    /// Makes the card's Allow, Deny and Go to wait out [`closing::SETTLE`]
    /// for the pointer from now, and starts the one wait that makes them
    /// live: one sleep on the pool, which comes home once and repaints, and
    /// is let go of if the card has gone or is waiting on a later one.
    fn hold_the_pointer(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(card) = self.ask_card.as_mut() else {
            return;
        };
        let until = card.hold_the_pointer(Instant::now());
        Self::wake_at(until, ctx, move |workspace, ctx| {
            if let Some(card) = workspace.ask_card.as_mut()
                && card.free_the_pointer(until)
            {
                ctx.notify();
            }
        });
    }

    /// Takes in what the frame just drawn found, which its layout and paint
    /// could not say themselves: how long the card's command is, and that it
    /// was on screen to its end. The frame was built before it knew — Allow
    /// inert — so the card is built again, and whether it has to be is what
    /// the caller asks the next frame for.
    pub fn frame_drawn(&mut self, ctx: &mut ViewContext<Self>) -> bool {
        let news = self
            .ask_card
            .as_ref()
            .is_some_and(|card| card.body().take_news());
        if news {
            ctx.notify();
        }
        // A sort moved the rows in this frame, and the list was scrolled
        // for where they were: see `Self::reveal_row`.
        if std::mem::take(&mut self.reveal_row) && self.scroll_row_into_view() {
            ctx.notify();
        }
        // The keyboard on a section that turned out to have nothing it can
        // stand on — the palette's row was a fact, not a control; a card that
        // became another card left the list with no rows — goes back to the
        // box rather than nowhere.
        if let Some(focus) = self.section_focus() {
            let nowhere = match focus.place() {
                Place::Control => !focus.has_controls(),
                Place::Rail => !focus.has_rows(),
                Place::Search => false,
            };
            if nowhere {
                focus.put(Place::Search);
                self.sync_input_keys();
                ctx.notify();
            }
        }
        // The header's chip changed shape in this frame, and has its presses
        // waiting: it is drawn again, live, once.
        if let Some(until) = self.header_chip.take_wake() {
            Self::wake_at(until, ctx, |_, ctx| ctx.notify());
        }
        // A control the pointer has just arrived on, whose card is due once
        // the pointer has rested there: the frame that shows it is drawn
        // then, whether or not anything else asks for one.
        if let Some(until) = self.tips.take_wake() {
            Self::wake_at(until, ctx, |_, ctx| ctx.notify());
        }
        news
    }

    /// Takes in that the questions the window holds have changed: one held,
    /// or one ended by what its connection said.
    ///
    /// A question arriving puts nothing up and takes no focus — the card
    /// opens only from a gesture — so all this does is redraw what shows
    /// them, and turn a card up on a question that has just ended to say so.
    /// A newer question from the same session ends the one before; the card
    /// stays on what it showed, and never moves on to the new one.
    pub(crate) fn asks_changed(&mut self, ctx: &mut ViewContext<Self>) {
        self.mirror_asks(ctx);
        self.tell_watches_the_asks();
        self.withdraw_an_ended_ask_card(ctx);
        ctx.notify();
    }

    /// Writes into each pane's session the question its row shows at once —
    /// see [`AgentSession::asking`] — now that the questions held may have
    /// changed, and asks for a look at a pane nobody is looking at whose
    /// agent has just begun asking.
    ///
    /// A pane that begins asking turns amber that moment, and that is a turn
    /// to needs input like any other: it posts the desktop's notice, under
    /// the pane's quiet, which names the agent, the tool and the tab and
    /// never the command — see [`Notice::needs_input`]. The notification
    /// Claude Code sends six seconds later finds the row amber already, and
    /// posts none.
    ///
    /// Only the mirror moves. The status the agent said stays as it was, so
    /// the control socket's watches hear of nothing — `asked` is told them
    /// beside this, by [`Self::tell_watches_the_asks`] — and a question
    /// ending puts back on the row exactly what the agent last said, never a
    /// running Crook made up for it: after Allow the next title or report
    /// says whether the agent went on.
    fn mirror_asks(&mut self, ctx: &mut ViewContext<Self>) {
        let looking = self.looking_at();
        let mirrored: Vec<(PaneId, Option<Asking>)> = self
            .tabs
            .panes()
            .map(|(_, pane)| pane.id())
            .map(|pane| {
                let asking = self.asks.shown_at_once_in(pane).map(|ask| Asking {
                    id: ask.id,
                    agent: ask.agent.name(),
                    tool: ask.tool(),
                    summary: ask.summary.clone(),
                });
                (pane, asking)
            })
            .filter(|(pane, asking)| {
                self.tabs
                    .pane(*pane)
                    .is_some_and(|open| open.session().asking != *asking)
            })
            .collect();
        for (pane, asking) in mirrored {
            let was = self.shown_before_a_report(pane);
            let Some(open) = self.tabs.pane_mut(pane) else {
                continue;
            };
            let session = open.session_mut();
            let begun = session.asking.is_none() && asking.is_some();
            let ended = match (&session.asking, &asking) {
                (Some(before), None) => self.asks.outcome(before.id).map(|outcome| outcome.how),
                _ => None,
            };
            session.asking = asking;
            // A question is news the moment it is asked.
            if begun {
                session.touch(SystemTime::now());
            }
            // The look a question asked for is owed for as long as the
            // question is, and for as long as its dialog may still be up:
            // after a hook gone, a time run out or answering turned off, it
            // is, waiting in the agent's own tab. Answered, there or here,
            // or its turn over, nothing is left to look at.
            let over = matches!(
                ended,
                Some(
                    How::Answered(_)
                        | How::Ended(
                            Cause::AtWorkAgain | Cause::AnsweredInAgent | Cause::TurnEnded
                        )
                )
            );
            if over && session.attention == Some(Attention::Asked) {
                session.attention = None;
            }
            // A notification's words are what the row shows until it is
            // read, as for the bell.
            if begun
                && looking != Some(pane)
                && !matches!(session.attention, Some(Attention::Notification(_)))
            {
                session.attention = Some(Attention::Asked);
            }
            if begun {
                self.tell_the_desktop(pane, was, ctx);
                self.keep_sorted(ctx);
            }
            ctx.notify();
        }
    }

    /// Tells the leads following a pane that its agent asked through Crook,
    /// or how that ended — the agent, the tool and how, never what it asked
    /// — once the questions have changed. See
    /// [`Asks::take_told`](crate::control::ask::Asks::take_told).
    ///
    /// Called from every road a question is held or ended by, within the
    /// same turn, so a stream hears of it in the order it happened.
    fn tell_watches_the_asks(&mut self) {
        let told = self.asks.take_told();
        self.watches.told(&told);
    }

    /// Turns the card to say its question is over, when the window has
    /// found it is: its hook gone, its time out, its pane closed, its turn
    /// ended, or a newer one asked. Its buttons wait again, since what they
    /// would do has changed under them.
    ///
    /// And keeps the list's keyboard where it belongs, closing a list left
    /// with nothing in it: see [`Self::follow_the_ask_list`].
    fn withdraw_an_ended_ask_card(&mut self, ctx: &mut ViewContext<Self>) {
        self.follow_the_ask_list(ctx);
        let Some(card) = self.ask_card.as_ref() else {
            return;
        };
        if card.is_withdrawn() || self.asks.get(card.ask()).is_some() {
            return;
        }
        let why = answering::ended(&self.asks, card.ask());
        self.withdraw_ask_card(why, ctx);
    }

    /// Turns the card to the face of a question that is over, for `why`.
    fn withdraw_ask_card(&mut self, why: Withdrawn, ctx: &mut ViewContext<Self>) {
        let Some(card) = self.ask_card.as_mut() else {
            return;
        };
        card.withdraw(why);
        card.unsettle(Instant::now());
        self.hold_the_pointer(ctx);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes in a press on the card, or a key it was asked about.
    fn apply_ask_action(&mut self, action: AskAction, ctx: &mut ViewContext<Self>) {
        match action {
            AskAction::Choose(button) => {
                if let Some(card) = self.ask_card.as_mut() {
                    card.choose(button, Instant::now());
                    ctx.notify();
                }
            }
            // The wait it restarts was written down when the key was asked
            // about, and nothing on the card changes.
            AskAction::TooSoon => {}
            AskAction::HoldKeys => self.hold_the_keys(),
            AskAction::Scrolled => ctx.notify(),
            // What it shows changes under the pointer: the buttons wait
            // again, as when the card's face changes.
            AskAction::AsWritten => {
                if let Some(card) = self.ask_card.as_mut() {
                    card.toggle_as_written();
                    card.unsettle(Instant::now());
                    self.hold_the_pointer(ctx);
                    ctx.notify();
                }
            }
            // One face back: a card to the list it was opened from, if it
            // was, and the list to nothing.
            AskAction::NotNow => {
                if self.ask_card.is_some() {
                    self.close_ask_card(ctx);
                } else {
                    self.close_ask_list(ctx);
                }
            }
            AskAction::Pick(ask) => {
                if self.ask_card.is_none()
                    && let Some(list) = self.ask_list.as_ref()
                {
                    list.pick(ask, &self.asks);
                    ctx.notify();
                }
            }
            // From the list only, and only ever the card: the card is what
            // answers, once its own gates have let a press through.
            AskAction::Open(ask) => {
                if self.ask_card.is_none()
                    && self.ask_list.is_some()
                    && self.asks.get(ask).is_some()
                {
                    if let Some(list) = self.ask_list.as_ref() {
                        list.pick(ask, &self.asks);
                    }
                    self.open_ask_card(ask, ctx);
                }
            }
            AskAction::GoTo { ask, digest, by } => self.go_to_asking_tab(ask, digest, by, ctx),
            AskAction::Answer {
                ask,
                digest,
                decision,
                by,
            } => self.answer_ask(ask, digest, decision, by, ctx),
        }
    }

    /// Whether a press `by` the keyboard or the pointer, on the card about
    /// question `ask`, is one the card's time gates let through at `now`.
    fn ask_card_lets_through(
        &self,
        ask: crate::control::ask::AskId,
        by: super::action::Pressed,
        now: Instant,
    ) -> bool {
        let Some(card) = self.ask_card.as_ref() else {
            return false;
        };
        card.ask() == ask
            && now >= card.pointer_live_at()
            && match by {
                super::action::Pressed::Keys => card.press_has_settled(now),
                super::action::Pressed::Pointer => card.pointer_is_live(now),
            }
    }

    /// Answers question `ask` with `decision`: **the one place an agent is
    /// answered from.**
    ///
    /// Everything the card showed is looked at again, at the press: that the
    /// card is up on this question, that `digest` is the question's own,
    /// that it is still held with its hook waiting and is one this window may
    /// answer, that the press came after the card's time gates, and, for
    /// Allow, that the command was read to its end. Anything else sends
    /// nothing and turns the card to say the request changed or ended.
    ///
    /// Sent, the card closes — and never moves on to another question — and
    /// the row's status is left alone: the agent's next report says what it
    /// did, which is more than a sent answer can. See [`answering`].
    fn answer_ask(
        &mut self,
        ask: crate::control::ask::AskId,
        digest: [u8; 32],
        decision: crate::control::ask::Choice,
        by: super::action::Pressed,
        ctx: &mut ViewContext<Self>,
    ) {
        let now = Instant::now();
        let Some(card) = self.ask_card.as_ref() else {
            return;
        };
        let held = self.asks.get(ask).filter(|held| {
            held.digest == digest && held.cannot_answer.is_none() && held.pane == card.pane()
        });
        // Checked again here, beside the rest, though turning it off ends
        // every question held: the switch is what says nothing is answered.
        let passes = self.general().answer_agents_from_crook
            && held.is_some()
            && card.digest() == digest
            && !card.is_withdrawn()
            && self.ask_card_lets_through(ask, by, now)
            && (decision != crate::control::ask::Choice::Allow || card.body().read_to_end());
        if !passes {
            self.withdraw_ask_card(Withdrawn::Changed, ctx);
            return;
        }
        let delivered = self.asks.deliver(ask, &digest, decision);
        self.mirror_asks(ctx);
        self.tell_watches_the_asks();
        match delivered {
            crate::control::ask::Delivery::Delivered => self.close_ask_card(ctx),
            crate::control::ask::Delivery::TooLate
            | crate::control::ask::Delivery::Stale
            | crate::control::ask::Delivery::ReadOnly => {
                self.withdraw_ask_card(Withdrawn::Changed, ctx);
            }
        }
    }

    /// Goes to the tab question `ask` was asked in, the way "Next tab
    /// waiting for you" goes to one, and takes the card down — once the
    /// card's gates let it, since what it hands the keyboard to is the
    /// agent's own dialog, whose default is Yes.
    fn go_to_asking_tab(
        &mut self,
        ask: crate::control::ask::AskId,
        digest: [u8; 32],
        by: super::action::Pressed,
        ctx: &mut ViewContext<Self>,
    ) {
        let now = Instant::now();
        let Some(card) = self.ask_card.as_ref() else {
            return;
        };
        let pane = card.pane();
        if card.digest() != digest
            || !self.ask_card_lets_through(ask, by, now)
            || self.tabs.pane(pane).is_none()
        {
            return;
        }
        // The pane is the agent's, and its dialog is up with Yes as its
        // default and a digit for each answer: the Enter that pressed Go to,
        // held a moment too long, would repeat into it, and so would keys
        // typed on. The close keeps them from it until the keyboard has been
        // still. The list it may have been opened from goes too: the person
        // has gone to the tab.
        self.ask_list = None;
        self.close_ask_card(ctx);
        self.handle_action(&WorkspaceAction::ShowSection(None), ctx);
        self.handle_action(&WorkspaceAction::Tab(TabAction::FocusPane(pane)), ctx);
    }

    /// The window has just taken the keyboard.
    ///
    /// Whatever is typed in the moment after is likely to have been meant for
    /// wherever the keyboard was before, so the card an agent's question is
    /// answered on waits again, for the keyboard and for the pointer alike.
    /// See [`answering`]. The question a close asks does not: it takes its
    /// keys at once, and starts on Cancel. See [`closing`].
    pub fn window_focused(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(card) = self.ask_card.as_ref() {
            card.unsettle(Instant::now());
            self.hold_the_pointer(ctx);
            ctx.notify();
        }
    }

    /// Whether quitting now would stop to ask, which is what the window's
    /// close would do — answered without putting the question up, for
    /// macOS's Quit, which has to be told yes or no on the spot. See
    /// `workspace::closing`.
    pub fn asks_before_quitting(&self) -> bool {
        closing::quitting_asks(self.general().ask_before_ending_agents, &self.tabs)
    }

    /// Asks before `close` ends anything still working, and says whether it
    /// asked.
    ///
    /// `false` is the ordinary answer — nothing it would end is working, or
    /// the person turned the question off — and the caller goes on with the
    /// close. `true` means the close is held by the question now, and goes or
    /// does not with the answer. A second close while one is held asks
    /// again, about itself: the latest thing a person asked for is the one
    /// the card has to be about.
    fn ask_before(&mut self, close: Close, ctx: &mut ViewContext<Self>) -> bool {
        if !self.general().ask_before_ending_agents {
            return false;
        }
        let Some(question) = Question::about(close, &self.tabs) else {
            return false;
        };

        // Two popups are never up at once. A plugin's floating surface is the
        // one this cannot take down — it is the plugin's to close — so the
        // card is painted above it instead and claims its keys first. The
        // card an agent's question is answered on goes first of all: a close
        // is about ending the agent that is asking. It goes as it does
        // however else it closes, keeping the keys from what has the
        // keyboard after it — the question's own keys come first, so it
        // keeps nothing from them — since the key that closed the window may
        // be held, and the agent's dialog under the card has Yes as its
        // default. See [`Self::close_ask_card`].
        if self.ask_card.take().is_some() {
            self.hold_the_keys();
        }
        self.ask_list = None;
        self.close_menu();
        self.close_tab_context_menu(ctx);
        self.close_tab_menu(ctx);
        self.close_block_menu(ctx);
        self.host.take_panels_down();

        self.closing = Some(question);
        self.sync_input_keys();
        ctx.notify();
        true
    }

    /// Does what a close asked for, with no question: quits, or applies the
    /// strip's own close and quits if that took the last tab.
    fn close_now(&mut self, close: Close, ctx: &mut ViewContext<Self>) {
        match close {
            Close::Window => (self.quit)(),
            Close::Strip(action) => {
                if self.apply(action, ctx) == TabEffect::CloseWindow {
                    (self.quit)();
                }
            }
        }
    }

    /// Answers the question a close is waiting on, or moves the keyboard
    /// between its two buttons.
    ///
    /// The question is taken down *before* the close runs, so a close that
    /// takes the last tab finds no card to keep in step on its way out, and a
    /// Cancel is nothing but the card going.
    ///
    /// Either way, when the pane it leaves the keyboard on — the one it was
    /// on, or the one a close moves it to — is an agent that is asking, the
    /// keys are kept from it until the keyboard has been still, as they are
    /// once an agent's card is down: its permission dialog may be up with
    /// Yes as its default, and the Enter that pressed Cancel may be held.
    /// The close itself is not held back. See [`Self::close_ask_card`].
    fn answer_closing(&mut self, answer: EndingAction, ctx: &mut ViewContext<Self>) {
        match answer {
            EndingAction::Choose(button) => {
                if let Some(question) = self.closing.as_mut() {
                    question.choose(button);
                    ctx.notify();
                }
                return;
            }
            EndingAction::Cancel | EndingAction::End => {}
        }
        let Some(question) = self.closing.take() else {
            return;
        };
        self.sync_input_keys();
        ctx.notify();
        if answer == EndingAction::End {
            // Worked out again against the strip as it is now, the way the
            // close itself will be: "Close other tabs" ends whichever tabs are
            // others *now*, and a tab an agent opened while the card was up is
            // one of them. Ending work the card never named is what the card
            // exists to prevent, so what it would end that it did not name is
            // asked about first — on a fresh card, whose wait for the keyboard
            // to be still starts over, so the press that answered this one
            // cannot answer that one too.
            let unnamed = question
                .close
                .working(&self.tabs)
                .into_iter()
                .any(|pane| !question.working().contains(&pane));
            if unnamed && self.ask_before(question.close, ctx) {
                return;
            }
            self.close_now(question.close, ctx);
        }
        if self.focused_agent_is_asking() {
            self.hold_the_keys();
        }
    }

    /// Whether the pane with the keyboard is an agent that is asking for a
    /// permission: one whose question the window holds, or whose row says
    /// it has an approval up — its dialog, with Yes as its default, held by
    /// the window or not. What keeps the keys from it after the close
    /// question goes; a shell, an agent at work, or one waiting for its next
    /// prompt — Claude Code's "waiting for your input", where there is no
    /// dialog and a person is about to type — has them back at once, as it
    /// always had.
    fn focused_agent_is_asking(&self) -> bool {
        self.tabs.focused_pane_id().is_some_and(|pane| {
            self.asks.in_pane(pane).is_some()
                || self
                    .tabs
                    .pane(pane)
                    .is_some_and(|open| asks_for_an_approval(open.session()))
        })
    }

    /// The menu a block opens, which is about that block.
    pub(crate) fn block_menu(&self) -> &BlockMenuState {
        &self.block_menu
    }

    /// Whether anything has put a group in the block menu.
    ///
    /// The dots are drawn only where the answer is yes, and opening the menu
    /// is refused where it is no. Nothing declares the slot when
    /// [`crook/blocks`](crate::plugins::blocks) is switched off, and a control
    /// that opened an empty popup would be a plugin that was disabled and left
    /// its button behind.
    pub(super) fn block_menu_is_available(&self) -> bool {
        !self
            .host
            .slots()
            .is_empty(crate::plugins::blocks::BLOCK_MENU)
    }

    /// The Themes panel's state.
    pub(super) fn theme_panel(&self) -> &ThemePanelState {
        &self.panel
    }

    /// Whether the Themes panel is up.
    #[cfg(test)]
    pub fn is_theme_panel_open(&self) -> bool {
        self.panel.open
    }

    /// Opens the Themes panel, for a run that was asked to start on it.
    ///
    /// The same two actions a click on the settings row and a click on the `+`
    /// send, so a snapshot of the panel is a snapshot of the real thing.
    pub fn open_theme_panel(&mut self, creating: bool, ctx: &mut ViewContext<Self>) {
        self.apply_theme_action(ThemeAction::OpenPanel, ctx);
        if creating {
            self.apply_theme_action(ThemeAction::StartCreating, ctx);
        }
    }

    /// Presses the creator's Create.
    pub fn create_theme(&mut self, ctx: &mut ViewContext<Self>) {
        self.apply_theme_action(ThemeAction::Create, ctx);
    }

    /// Whether it is showing the creator.
    #[cfg(test)]
    pub fn is_creating_theme(&self) -> bool {
        self.panel.mode == Mode::Creating
    }

    /// The Changes column's state.
    pub(super) fn changes_panel(&self) -> &ChangesPanelState {
        &self.changes
    }

    /// Whether the Changes column is up.
    pub fn is_changes_panel_open(&self) -> bool {
        self.changes.open
    }

    /// Puts the Changes column up on the focused pane's repository, or takes
    /// it down. What `crook/changes/toggle` does, from the palette, a chord
    /// or a tab's menu.
    pub fn toggle_changes_panel(&mut self, ctx: &mut ViewContext<Self>) {
        if self.changes.open {
            self.close_changes_panel(ctx);
            return;
        }
        // Crook's own environment, the one it was started with — not a pane
        // shell's, which may have set `$VISUAL` in its rc file and cannot say
        // so to anything outside it. Read once per opening rather than on the
        // render path, where the button would read it every frame.
        let editor = Editor::from_environment();
        self.changes.set_elsewhere(self.changes_elsewhere());
        if let Some(directory) =
            self.changes
                .open(self.changes_tab(), self.changes_directory(), editor)
        {
            self.look_for_checkout(directory, ctx);
        }
        ctx.notify();
    }

    /// Takes the Changes column down.
    fn close_changes_panel(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.changes.open {
            return;
        }
        self.changes.close();
        // A comment field goes with the column, and the keyboard it had goes
        // back to the pane.
        self.sync_input_keys();
        ctx.notify();
    }

    /// Where the focused pane says it is: what the Changes column looks for
    /// the checkout of. Read off the session, never off the disk.
    fn changes_directory(&self) -> Option<PathBuf> {
        self.tabs
            .focused_pane_id()
            .and_then(|pane| self.tabs.pane(pane))
            .and_then(|pane| pane.session().working_directory.clone())
    }

    /// The machine the focused pane is on, when that is not this one: where
    /// the Changes column has no directory to read, and says so.
    fn changes_elsewhere(&self) -> Option<String> {
        self.tabs
            .focused_pane_id()
            .and_then(|pane| self.tabs.pane(pane))
            .and_then(|pane| pane.session().remote.as_ref())
            .map(|remote| remote.host.clone())
    }

    /// The tab the Changes column is about: the one in front, whose focused
    /// pane it follows.
    fn changes_tab(&self) -> Option<TabId> {
        self.tabs.active().map(Tab::id)
    }

    /// Points the column at the focused pane's repository, if that is not
    /// where it is already looking.
    ///
    /// Called after everything that can change the answer: a tab chosen, a
    /// pane focused or closed, a shell reporting a new directory. Another
    /// tab on the same repository is a move too, because its review is its
    /// own and its comments are anchored against a read of their own.
    ///
    /// Only the pane's directory is compared here. Which repository that is
    /// in is found on the background pool, by [`Self::look_for_checkout`],
    /// and a `cd` inside the one the column shows reads nothing again once
    /// the answer says so: see [`ChangesPanelState::follow`].
    fn follow_changes(&mut self, ctx: &mut ViewContext<Self>) {
        // Whether the column is up or not: a review is kept while the column
        // is down, and a closed tab's is one nobody can come back to.
        let tabs = &self.tabs;
        self.changes.forget_tabs(|tab| tabs.get(tab).is_some());
        if !self.changes.open {
            return;
        }
        let directory = self.changes_directory();
        let tab = self.changes_tab();
        let elsewhere = self.changes_elsewhere();
        if directory == self.changes.directory
            && tab == self.changes.tab()
            && elsewhere == self.changes.elsewhere
        {
            return;
        }
        self.changes.set_elsewhere(elsewhere);
        if let Some(directory) = self.changes.follow(tab, directory) {
            self.look_for_checkout(directory, ctx);
        }
        self.sync_input_keys();
        ctx.notify();
    }

    /// Finds the checkout `directory` is in on the background pool, and
    /// points the Changes column there if the focused pane is still in it.
    ///
    /// The walk up for `.git` was done on this thread once, on the ground
    /// that it is a handful of syscalls and no subprocess, cheap enough for
    /// every move of the strip. It is, on a local disk. On a network mount
    /// whose server has gone, each of those syscalls blocks for as long as
    /// the mount does — for good, on a hard NFS mount — and with the column
    /// open, choosing the tab whose shell is there, or any report from that
    /// shell, would stop the window drawing and taking keys.
    fn look_for_checkout(&mut self, directory: PathBuf, ctx: &mut ViewContext<Self>) {
        let find = self.find_checkout.clone();
        let finding = ctx.background().spawn(async move {
            let target = find(directory.clone());
            (directory, target)
        });
        ctx.spawn(finding, |workspace, (directory, target), ctx| {
            let Some(epoch) = workspace.changes.found(&directory, target) else {
                return;
            };
            workspace.read_changes(epoch, ctx);
            // Another checkout is another review, and a comment field on
            // the last one goes with it: the keyboard goes back to the pane.
            workspace.sync_input_keys();
            ctx.notify();
        })
        .detach();
    }

    /// Reads the column's repository again, unless it is down or a read is
    /// already on its way.
    fn refresh_changes(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(epoch) = self.changes.refresh() {
            self.read_changes(epoch, ctx);
            ctx.notify();
        }
    }

    /// Reads what the column shows on the background pool, and lands it if
    /// it is still the answer to the question being asked.
    fn read_changes(&mut self, epoch: u64, ctx: &mut ViewContext<Self>) {
        let Some(target) = self.changes.target.clone() else {
            return;
        };
        let reading = ctx
            .background()
            .spawn(async move { crate::git::changes::overview(&target) });
        ctx.spawn(reading, move |workspace, read, ctx| {
            let Some(again) = workspace.changes.land(epoch, read) else {
                return;
            };
            for read in again {
                workspace.read_hunks(read, ctx);
            }
            // A read can take a comment field down with the file it was on,
            // and the keyboard has to go back to the pane with it.
            workspace.sync_input_keys();
            ctx.notify();
        })
        .detach();
    }

    /// Reads one file's diff on the background pool.
    fn read_hunks(&mut self, read: HunkRead, ctx: &mut ViewContext<Self>) {
        let HunkRead {
            repository,
            base,
            file,
            ticket,
        } = read;
        let path = file.path.clone();
        let reading = ctx.background().spawn(async move {
            crate::git::changes::hunks(&repository, &base, &file).map_err(|error| error.to_string())
        });
        ctx.spawn(reading, move |workspace, read, ctx| {
            if workspace.changes.land_hunks(&path, ticket, read) {
                // The line a comment was being typed on can be gone from
                // what came back, and the field with it.
                workspace.sync_input_keys();
                ctx.notify();
            }
        })
        .detach();
    }

    /// What a press in the Changes column asks for.
    fn apply_changes_action(&mut self, action: ChangesAction, ctx: &mut ViewContext<Self>) {
        match action {
            ChangesAction::Close => self.close_changes_panel(ctx),
            ChangesAction::Refresh => self.refresh_changes(ctx),
            ChangesAction::ToggleFile(index) => {
                if let Some(read) = self.changes.toggle(index) {
                    self.read_hunks(read, ctx);
                }
                // Folding a file takes a comment field on it down, and the
                // keyboard has to go back to where it was.
                self.sync_input_keys();
                ctx.notify();
            }
            ChangesAction::Comment { file, line } => {
                if self.changes.start_comment(file, line) {
                    // The keyboard goes to the field, so it has to leave the
                    // search box if it was there: one field is typed into
                    // at a time.
                    self.stop_searching();
                    self.sync_input_keys();
                    ctx.notify();
                }
            }
            ChangesAction::FocusComment => {
                if self.changes.focus_draft(true) {
                    self.stop_searching();
                    self.sync_input_keys();
                    ctx.notify();
                }
            }
            ChangesAction::AddComment => {
                self.changes.add_comment();
                self.sync_input_keys();
                ctx.notify();
            }
            ChangesAction::CancelComment => {
                self.changes.cancel_comment();
                self.sync_input_keys();
                ctx.notify();
            }
            ChangesAction::RemoveComment(id) => {
                if self.changes.remove_comment(id) {
                    ctx.notify();
                }
            }
            ChangesAction::Send => self.send_review(ctx),
            ChangesAction::CopyReview => self.copy_review(ctx),
            ChangesAction::DismissNote => {
                self.changes.dismiss_note();
                ctx.notify();
            }
            ChangesAction::TakeKeys => {
                if !self.changes.open {
                    self.toggle_changes_panel(ctx);
                }
                if !self.changes.open {
                    return;
                }
                // One field is typed into at a time, and a person asking for
                // the column is leaving the box and the comment field.
                self.stop_searching();
                self.changes.focus_draft(false);
                self.changes.take_keys();
                self.sync_input_keys();
                ctx.notify();
            }
            ChangesAction::Key(key) => {
                if key == SettingsKey::Escape {
                    self.changes.release_keys();
                } else if let Some(action) = self.changes.walk(key) {
                    self.apply_changes_action(action, ctx);
                }
                self.sync_input_keys();
                ctx.notify();
            }
            ChangesAction::OpenFile(index) => {
                let Some(overview) = self.changes.overview() else {
                    return;
                };
                let Some(file) = overview.files.get(index) else {
                    return;
                };
                let listed = file.path.clone();
                let path = overview.repository.join(&file.path);
                // The first changed line once the diff has said which it is,
                // and the top of the file until then.
                let line = self
                    .changes
                    .diff(&file.path)
                    .and_then(|diff| diff.first_line)
                    .unwrap_or(1);
                let Some(editor) = self.changes.editor() else {
                    return;
                };
                let started = editor.open(&path, line).map_err(|error| {
                    log::warn!(
                        "could not start {} on {}: {error}",
                        editor.name(),
                        path.display()
                    );
                    format!("Could not start {}: {error}", editor.name())
                });
                self.changes.opened(&listed, started);
                ctx.notify();
            }
            ChangesAction::CopyPath(index) => {
                let path = self
                    .changes
                    .overview()
                    .and_then(|overview| overview.files.get(index))
                    .map(|file| file.path.to_string_lossy().into_owned());
                if let Some(path) = path {
                    self.clipboard.write(&path);
                }
            }
            ChangesAction::CopyDiff(index) => {
                let patch = self
                    .changes
                    .overview()
                    .and_then(|overview| overview.files.get(index))
                    .and_then(|file| self.changes.diff(&file.path))
                    .filter(|diff| !diff.binary && !diff.cut)
                    .map(|diff| diff.patch.clone());
                if let Some(patch) = patch {
                    self.clipboard.write(&patch);
                }
            }
        }
    }

    /// The review the Changes column holds for the tab in front, as the
    /// message it would send: `None` with no comment to send.
    ///
    /// The heading names the checkout's head the way its row does, read
    /// off `.git/HEAD` here rather than kept, since it is read once a press.
    fn review_message(&self) -> Option<String> {
        let repository = &self.changes.overview()?.repository;
        let head = crate::git::current_branch(repository);
        self.changes
            .review(head.as_ref().map(crate::git::Head::label))
    }

    /// Which pane of the tab in front a review of `repository` goes to.
    ///
    /// The one with an agent in it: a pane whose agent has reported and
    /// whose shell is not listening (see [`a_shell_is_listening`]) — the
    /// focused one if it is such a pane, else the first such in the tab,
    /// among those working in the repository the review is about, since a
    /// review of one checkout is no use to an agent in another. With no such
    /// pane, the focused one — which is the pane the column is about, and
    /// which may be running an agent that says nothing of itself.
    ///
    /// The shell, and not the report alone, because a report outlives the
    /// agent that made it. The hooks say `idle` when a session ends, and the
    /// shell ending the command takes back only a report of running or
    /// waiting (`settle_agent` in `crook_terminal`), so the pane of an agent
    /// that has exited goes on saying [`StatusSource::Agent`] from its
    /// prompt.
    pub(super) fn review_pane(&self, repository: &Path, app: &AppContext) -> Option<PaneId> {
        let panes = self.tabs.active()?.panes();
        let focused = panes.focused_id();
        let now = Instant::now();
        let agents: Vec<PaneId> = panes
            .iter()
            .filter(|pane| {
                let Some(reported) = agent_report(pane) else {
                    return false;
                };
                !self.terminal(pane.id(), app).is_some_and(|(_, snapshot)| {
                    a_shell_is_listening(&snapshot, Some(reported), now)
                })
            })
            .filter(|pane| {
                pane.session()
                    .working_directory
                    .clone()
                    .map(checkout_of)
                    .as_deref()
                    == Some(repository)
            })
            .map(Pane::id)
            .collect();
        agents
            .iter()
            .copied()
            .find(|pane| *pane == focused)
            .or_else(|| agents.first().copied())
            .or(Some(focused))
    }

    /// Pastes the review into the tab's agent, and puts the keyboard there.
    ///
    /// Only ever on the press: nothing else in the column writes to a pane.
    /// Pasted and not typed, and never followed by Enter — the message lands
    /// in the agent's prompt for the person to read, change and send, and a
    /// review is the kind of thing a person wants one last look at. So it
    /// goes only to a program that has asked for bracketed paste: without
    /// the markers every newline is the Enter key, and the first line of the
    /// review would be submitted on its own. And never to a shell's prompt,
    /// where the lines of a review are commands — `> +    let b = 3;` is a
    /// redirection that writes a file into the very tree this column
    /// promises not to touch. Whatever the pane last heard from an agent:
    /// the shell an agent exited to is a shell, see [`Self::review_pane`].
    ///
    /// The comments go when the paste did, and stay for every reason it did
    /// not.
    fn send_review(&mut self, ctx: &mut ViewContext<Self>) {
        let (Some(message), Some(repository)) = (
            self.review_message(),
            self.changes
                .overview()
                .map(|overview| overview.repository.clone()),
        ) else {
            return;
        };
        let Some(pane) = self.review_pane(&repository, ctx) else {
            return;
        };
        let Some((title, reported)) = self
            .tabs
            .pane(pane)
            .map(|found| (found.title().to_owned(), agent_report(found)))
        else {
            return;
        };

        let refusal = match self.terminal(pane, ctx) {
            None => Some(format!(
                "{title} has no shell any more. The comments are kept."
            )),
            Some((_, snapshot)) if a_shell_is_listening(&snapshot, reported, Instant::now()) => {
                Some(format!(
                    "{title} is at a shell prompt, where a review would be run as commands. \
                     Start the agent there first, or copy the review."
                ))
            }
            Some((handle, _)) => match handle.paste_bracketed(&message) {
                BracketedPaste::Sent => None,
                BracketedPaste::NotAsked => Some(format!(
                    "What is running in {title} has not turned on bracketed paste, so every line \
                     of the review would arrive as its own Enter. Copy the review instead."
                )),
                BracketedPaste::Failed => Some(format!(
                    "Could not paste into {title}. The comments are kept."
                )),
            },
        };
        if let Some(refusal) = refusal {
            self.changes.say(refusal);
            ctx.notify();
            return;
        }

        let count = self.changes.comments().len();
        self.changes.sent();
        // Through the ordinary path, so the pane is focused exactly as a
        // click on it would focus it — tab, keyboard, attention and all.
        self.handle_action(&WorkspaceAction::Tab(TabAction::FocusPane(pane)), ctx);
        self.changes.say(format!(
            "Pasted {} into {title}. Read it there, and press Enter to send it.",
            match count {
                1 => "1 comment".to_owned(),
                count => format!("{count} comments"),
            }
        ));
        ctx.notify();
    }

    /// Puts the review on the clipboard, for an agent that is not in a pane
    /// here. The comments stay: a copy is not a send.
    fn copy_review(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(message) = self.review_message() else {
            return;
        };
        let note = if self.clipboard.write(&message) {
            "Copied the review to the clipboard."
        } else {
            "There is no clipboard here to copy the review to."
        };
        self.changes.say(note.to_owned());
        ctx.notify();
    }

    /// Whether the keyboard is the Changes column's comment field's rather
    /// than the pane's.
    ///
    /// The field sits beside the panes, as the tab search box does, so it
    /// takes the keyboard the same way: only when a person put it there, and
    /// never from under anything that has taken the keyboard from every
    /// field — a menu, the Themes panel, a plugin's surface, the search box.
    ///
    /// And it gives the keyboard up the same way, to a person going
    /// somewhere else with it — a click on a pane, a section shown, another
    /// field pressed, the find bar opened — and never to a read that came
    /// home while they typed (see `Adrift` in the column).
    pub(super) fn changes_takes_keys(&self) -> bool {
        self.changes.open
            && self.changes.draft_is_focused()
            && !self.panel.open
            && !self.a_popup_is_open()
            && !self.search_takes_keys()
    }

    /// Whether the keyboard is the Changes column's rows' rather than the
    /// pane's, or the section's: a person put it there with
    /// `crook/changes/focus`, the comment field does not have it, and nothing
    /// has taken the keyboard from every field — the clauses
    /// [`Self::changes_takes_keys`] asks, for its reasons.
    ///
    /// Given up the way the comment field's is, to a person going somewhere
    /// else with it — and on Escape, which gives it back to the pane with the
    /// column left up.
    pub(super) fn column_takes_keys(&self) -> bool {
        self.changes.open
            && self.changes.wants_keys()
            && !self.changes.draft_is_focused()
            && !self.panel.open
            && !self.a_popup_is_open()
            && !self.search_takes_keys()
    }

    /// What a keystroke means to the Changes column's rows while the keyboard
    /// is in them: the settings' walk, over the column's controls. A
    /// character is nobody's — there is no field among the rows to type it
    /// into, and the pane behind does not have the keyboard — and a chord is
    /// left to the bindings.
    fn column_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !self.column_takes_keys() {
            return None;
        }
        let key = settings_page::focus::key_for(Place::Control, keystroke)?;
        Some(WorkspaceAction::Changes(ChangesAction::Key(key)))
    }

    /// What a keystroke means to the comment field, if it means anything:
    /// Enter keeps the comment and Escape throws it away. Both are taken
    /// here rather than left to the field, which answers Escape by emptying
    /// itself and Enter by nothing — the search box's arrangement, for its
    /// reason.
    fn changes_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !keystroke.modifiers.is_empty() {
            return None;
        }
        let action = match keystroke.key.as_str() {
            "escape" => ChangesAction::CancelComment,
            "enter" => ChangesAction::AddComment,
            _ => return None,
        };
        Some(WorkspaceAction::Changes(action))
    }

    /// Puts `overview` in front of the Changes column as though a read had
    /// brought it home, opening the column on it.
    ///
    /// The way a test shows the column a repository of any shape without
    /// building it on disk, and the way the snapshot shows it one it read
    /// itself — the same seam [`GitModel::record`] is for the tab rows.
    pub(crate) fn show_changes(
        &mut self,
        overview: crate::git::changes::Overview,
        ctx: &mut ViewContext<Self>,
    ) {
        let tab = self.changes_tab();
        if !self.changes.open {
            // Opened with nothing to look for: the overview in hand already
            // says where the focused pane's checkout is.
            self.changes.open(tab, None, Editor::from_environment());
        }
        let epoch = self
            .changes
            .show(tab, self.changes_directory(), overview.repository.clone());
        if let Some(epoch) = epoch
            && let Some(again) = self.changes.land(epoch, Ok(overview))
        {
            for read in again {
                self.read_hunks(read, ctx);
            }
        }
        ctx.notify();
    }

    /// Lands `overview` as the answer to a refresh of what the column is
    /// already showing — a read of the same repository that came home with
    /// other files — for a test.
    #[cfg(test)]
    pub(crate) fn refresh_changes_with(
        &mut self,
        overview: crate::git::changes::Overview,
        ctx: &mut ViewContext<Self>,
    ) {
        if let Some(epoch) = self.changes.refresh()
            && let Some(again) = self.changes.land(epoch, Ok(overview))
        {
            for read in again {
                self.read_hunks(read, ctx);
            }
        }
        ctx.notify();
    }

    /// Opens the Changes column on the directory the process is running in,
    /// read *now*, with the first file that has lines to show showing them —
    /// for a run that was asked to start with it up.
    ///
    /// Blocking, and only here: a snapshot draws one frame and would
    /// otherwise photograph the column saying it is reading. The demo's
    /// directories are invented, so the focused pane is pointed at the real
    /// one first, which is a repository whenever anybody is taking this
    /// picture — the worktree menu's snapshot does the same.
    pub fn open_changes_for_snapshot(&mut self, ctx: &mut ViewContext<Self>) {
        if let Some(directory) = std::env::current_dir().ok().filter(|path| path.is_dir())
            && let Some(pane) = self.tabs.focused_pane_id()
        {
            self.update_session(pane, ctx, |session| {
                session.working_directory = Some(directory);
            });
        }
        let Some(directory) = self.changes_directory() else {
            return;
        };
        let target = checkout_of(directory.clone());
        let overview = match crate::git::changes::overview(&target) {
            Ok(overview) => overview,
            Err(problem) => {
                // The picture is of the column saying so, which is what a
                // person would see.
                let tab = self.changes_tab();
                self.changes.open(tab, None, None);
                if let Some(epoch) = self.changes.show(tab, Some(directory), target) {
                    self.changes.land(epoch, Err(problem));
                }
                ctx.notify();
                return;
            }
        };
        let paths: Vec<PathBuf> = overview
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        self.show_changes(overview, ctx);

        for (index, path) in paths.iter().enumerate() {
            if let Some(read) = self.changes.toggle(index) {
                let diff = crate::git::changes::hunks(&read.repository, &read.base, &read.file)
                    .map_err(|error| error.to_string());
                self.changes.land_hunks(path, read.ticket, diff);
            }
            let shown = self.changes.is_expanded(path);
            if shown
                && self
                    .changes
                    .diff(path)
                    .is_some_and(|diff| !diff.lines.is_empty())
            {
                break;
            }
            if shown {
                self.changes.toggle(index);
            }
        }
        ctx.notify();
    }

    /// Whether one pane's field is listening to the keyboard.
    ///
    /// The answer `sync_input_keys` last wrote, read back — which is what a
    /// test asking "did the panel take the keyboard" wants to know.
    pub fn pane_takes_keys(&self, pane: PaneId) -> bool {
        self.inputs.get(&pane).is_some_and(|input| input.has_keys())
    }

    /// Every theme that can be chosen.
    ///
    /// The list both surfaces read. Refreshed when one of them opens rather
    /// than on the render path: reading it walks a directory, and a panel that
    /// did so while a pointer moved over it would `readdir` sixty times a
    /// second.
    pub(super) fn themes(&self) -> &[Available] {
        &self.themes
    }

    /// The files in the themes folder that could not be read, as of the same
    /// reading as [`Self::themes`].
    pub(super) fn unreadable_themes(&self) -> &[crate::theme::Unreadable] {
        &self.unreadable_themes
    }

    /// Points the themes folder somewhere else.
    ///
    /// For a test, and for a run that must not read or write the folder of
    /// whoever started it.
    /// Puts the worktrees Crook makes somewhere else.
    ///
    /// A test's, and only a test's: creating one writes a whole checkout to
    /// disk, and a suite that wrote into the data directory of whoever ran it
    /// would leave real repositories lying about on their machine.
    #[cfg(test)]
    pub fn set_worktrees_directory(&mut self, directory: PathBuf) {
        self.worktrees_directory = Some(directory);
    }

    /// Makes the worktree creator look for agents in these directories and
    /// nowhere else. A test's, for the reason the one above is.
    #[cfg(test)]
    pub fn set_agent_directories(&mut self, directories: crate::agent::SearchPath) {
        self.agent_directories = Some(directories);
    }

    #[cfg(test)]
    pub fn set_themes_directory(&mut self, directory: PathBuf) {
        self.themes_directory = Some(directory);
        self.refresh_themes();
    }

    /// Re-reads the themes folder, and keeps the keyboard's row pointing at
    /// the theme in force.
    fn refresh_themes(&mut self) {
        let listing = match self.themes_directory.as_deref() {
            Some(directory) => crate::theme::listing_in(directory),
            None => crate::theme::listing(),
        };
        self.themes = listing.available;
        self.unreadable_themes = listing.unreadable;
        self.select_theme_in_force();
    }

    /// Re-reads the themes folder while the panel is open, so a file edited in
    /// an editor takes effect in the window beside it.
    ///
    /// **A poll, and only while somebody is looking.** Warp watches its themes
    /// directory with a filesystem watcher; that is a dependency, a thread and
    /// a per-platform API for a folder that changes when a person is editing a
    /// theme — which is exactly when the panel is open. Closed, this costs
    /// nothing at all: the chain ends at the first tick that finds the panel
    /// gone, and an application that is idle by design stays idle.
    ///
    /// The read happens on the background pool, because it is a directory walk
    /// and a parse per file, and neither belongs on the thread that draws. The
    /// wait and the read are one task, so this is one of the chains
    /// [`crate::PARKED_WORKERS`] counts — the only one that comes and goes with
    /// a panel rather than running for the life of the window.
    fn watch_themes(&self, ctx: &mut ViewContext<Self>) {
        if !self.panel.open {
            return;
        }

        let directory = self.themes_directory.clone();
        let reading = ctx.background().spawn(async move {
            std::thread::sleep(THEMES_POLL);
            match directory.as_deref() {
                Some(directory) => crate::theme::listing_in(directory),
                None => crate::theme::listing(),
            }
        });

        ctx.spawn(reading, |workspace, listing, ctx| {
            workspace.adopt_themes(listing, ctx);
            workspace.watch_themes(ctx);
        })
        .detach();
    }

    /// Takes a freshly read themes folder, re-applying the theme in force if
    /// its own file is what changed.
    ///
    /// By *name*, which is the only way an edit can be noticed: the palette in
    /// force is the old one, so looking the theme up by palette would find the
    /// row it used to be and conclude nothing had happened.
    fn adopt_themes(&mut self, listing: crate::theme::Listing, ctx: &mut ViewContext<Self>) {
        // The creator paints a draft on the window. Re-applying anything under
        // it would replace a palette somebody is in the middle of choosing.
        if !self.panel.open
            || self.panel.mode == Mode::Creating
            || (self.themes == listing.available && self.unreadable_themes == listing.unreadable)
        {
            return;
        }

        self.themes = listing.available;
        self.unreadable_themes = listing.unreadable;
        let name = self.settings.theme().to_owned();
        if let Some(edited) = self
            .themes
            .iter()
            .find(|available| available.name == name)
            .map(|available| available.theme)
            && edited != theme()
        {
            crate::theme::set_theme(edited);
            self.sync_palette(ctx);
        }

        self.select_theme_in_force();
        ctx.notify();
    }

    /// Puts the keyboard's row on the theme that is on screen.
    ///
    /// By palette rather than by name, for the reason [`Self::theme_name`]
    /// answers by palette: under `--theme` the saved name is not what a person
    /// is looking at, and the row they would arrow away from has to be the one
    /// they can see.
    fn select_theme_in_force(&mut self) {
        let showing = theme();
        self.panel.selected = self
            .themes
            .iter()
            .position(|available| available.theme == showing)
            .unwrap_or(0);
    }

    /// What the rail row of the selected page says.
    #[cfg(test)]
    pub fn settings_page_title(&self) -> Option<String> {
        let id = self.page.selected(&self.host)?;
        self.host.settings_page_title(id)
    }

    /// The page whose rail row says `title`, however it is spelled.
    ///
    /// What `--settings appearance` resolves through, and what a test names a
    /// page by. The title rather than the key, because the title is what is
    /// written on the rail and the key is `owner/entry` — nobody types that,
    /// and a plugin's page should be as reachable as one of Crook's.
    pub fn settings_page_named(&self, title: &str) -> Option<PageId> {
        self.host
            .settings_pages()
            .into_iter()
            .find(|(_, name)| name.eq_ignore_ascii_case(title))
            .map(|(id, _)| id)
    }

    /// How far the tabs panel's list has been scrolled.
    pub(super) fn panel_scroll(&self) -> ScrollStateHandle {
        self.panel_scroll.clone()
    }

    /// Where the panel's rows were drawn on the last frame.
    pub(super) fn panel_rows(&self) -> RowGeometry {
        self.panel_rows.clone()
    }

    /// The search box above the tab list.
    pub(crate) fn panel_search(&self) -> &SearchState {
        &self.panel_search
    }

    /// Whether that box is on screen at all.
    ///
    /// It belongs to the tabs, so it is drawn when the tabs are. The Themes
    /// panel does not come into it: it is a column of its own beside the
    /// sidebar, and the tab list and its box stay where they were while it is
    /// up. Asked in two places and answered in one: the panel draws the box by
    /// it, and [`Self::search_takes_keys`] refuses the keyboard to a box
    /// nobody can see.
    pub(super) fn panel_search_is_showing(&self) -> bool {
        self.section.is_none() && self.tabs_panel_is_showing()
    }

    /// Whether the column down the left of the window is drawn at all.
    ///
    /// The tabs section is the one a person can hide, and the only one:
    /// every other section *is* its list — the settings' pages, the plugins,
    /// the store — and a sidebar that hid those would be a page with no way
    /// to its neighbours. So the column is there whenever a section is
    /// showing, and it is there for the tabs unless it was asked not to be.
    /// See [`GeneralOptions::show_tabs_panel`].
    ///
    /// In a window too narrow to dock it the setting is set aside rather than
    /// changed: the tabs are drawn only while the person has asked for them
    /// over the work, and they come back to whatever the setting says as
    /// soon as the window is wide enough again. See [`Self::tabs_panel_folds`].
    pub fn tabs_panel_is_showing(&self) -> bool {
        if self.section.is_some() {
            return true;
        }
        if self.window_is_narrow() {
            self.tabs_drawer_open
        } else {
            self.general().show_tabs_panel
        }
    }

    /// Whether this window is too narrow to dock columns beside its work.
    /// See [`tabs_panel::LEAST_WORK_WIDTH`] for where the line is and why.
    ///
    /// Measured against the panel's own width, so a person who dragged it
    /// wider folds it a little sooner and one who dragged it narrower keeps
    /// it a little longer — it is the room the work would be left that
    /// decides, not the window alone.
    pub(crate) fn window_is_narrow(&self) -> bool {
        tabs_panel::window_is_narrow(self.window_size.get().x(), self.tabs_panel_width())
    }

    /// Whether the tabs are folded out of the window rather than docked
    /// beside the work: the window is narrow, and it is the tabs that are
    /// showing in the sidebar.
    ///
    /// Only the tabs fold. Every other section *is* its list — the settings'
    /// pages, the plugins, the store — and folding one away would leave a
    /// page with no way to its neighbours; those are pages a person reads
    /// rather than work beside, so they keep their column at any width.
    ///
    /// Folded, the panel is reached through the header's button or the
    /// toggle chord, and comes up *over* the work, with the row of section
    /// buttons at its foot as always — so Sessions, Settings, Plugins and
    /// Store are never more than one press away.
    pub(crate) fn tabs_panel_folds(&self) -> bool {
        self.section.is_none() && self.window_is_narrow()
    }

    /// Whether the tabs panel is up over the work rather than beside it.
    pub(super) fn tabs_panel_floats(&self) -> bool {
        self.tabs_panel_folds() && self.tabs_drawer_open
    }

    /// The pointer state of the header's button that opens the folded tabs.
    pub(super) fn tabs_drawer_button(&self) -> MouseStateHandle {
        self.tabs_drawer_button.clone()
    }

    /// Opens the folded tabs over the work, or puts them away again.
    ///
    /// Putting them away takes with it what [`Self::set_tabs_panel_shown`]
    /// takes when the panel is hidden, and for its reason: a popup drawn by a
    /// list that is not on screen is one nobody can see and nobody can
    /// dismiss. Nothing is saved either way — see [`Self::tabs_drawer_open`].
    fn set_tabs_drawer_open(&mut self, open: bool, ctx: &mut ViewContext<Self>) {
        if self.tabs_drawer_open == open {
            return;
        }
        let was_drawn = self.tabs_panel_is_showing();
        self.tabs_drawer_open = open;
        if was_drawn && !self.tabs_panel_is_showing() {
            self.forget_the_tab_list(ctx);
        }
        self.sync_input_keys();
        ctx.notify();
    }

    /// Lets go of everything the tab list was holding, for a list that has
    /// just stopped being drawn: its menus, its search box and the keyboard
    /// that box may have had, and the row the pointer was over.
    fn forget_the_tab_list(&mut self, ctx: &mut ViewContext<Self>) {
        self.close_menu();
        self.close_tab_context_menu(ctx);
        self.forget_section_state();
        self.panel_search.clear();
        self.panel_search.set_focused(false);
    }

    /// Tells the workspace that the window it is drawn in is now a different
    /// width than `before`, the width it was last laid out at.
    ///
    /// The frame's size reaches no view — it is an argument to building the
    /// scene, and [`Self::window_size_cell`] is written without an update —
    /// so a window dragged across [`tabs_panel::LEAST_WORK_WIDTH`] would go
    /// on drawing the columns for the width it had before until something
    /// else asked for a frame. This is that ask, and it is made only on the
    /// crossing: every other step of a drag lays the same tree out again.
    ///
    /// Crossing either way puts folded tabs away. Narrowing has to, as the
    /// docked list stops being drawn; widening docks them again by the
    /// setting, and a person who narrows the window afterwards finds the
    /// tabs folded rather than floating over the work from some earlier
    /// press they no longer remember making.
    pub fn window_width_changed(&mut self, before: f32, ctx: &mut ViewContext<Self>) {
        let panel = self.tabs_panel_width();
        let was = tabs_panel::window_is_narrow(before, panel);
        if was == self.window_is_narrow() {
            return;
        }
        let list_was_drawn = self.section.is_none()
            && if was {
                self.tabs_drawer_open
            } else {
                self.general().show_tabs_panel
            };
        self.tabs_drawer_open = false;
        if list_was_drawn && !self.tabs_panel_is_showing() {
            self.forget_the_tab_list(ctx);
        }
        self.sync_input_keys();
        ctx.notify();
    }

    /// How wide the tabs panel is drawn. See
    /// [`GeneralOptions::tabs_panel_width`].
    pub fn tabs_panel_width(&self) -> f32 {
        tabs_panel::panel_width(self.general().tabs_panel_width)
    }

    /// The drag of the panel's edge, for the panel to start and follow.
    pub(super) fn panel_resize(&self) -> &PanelResize {
        &self.panel_resize
    }

    /// Draws the tabs panel `width` wide, and writes the width down when
    /// `save` says the drag is over.
    ///
    /// Not [`Self::set_general`] for every step of a drag: that saves, and a
    /// drag is a step per pixel the pointer moves, each of which would be a
    /// file written for a width nobody stopped at.
    fn resize_tabs_panel(&mut self, width: f32, save: bool, ctx: &mut ViewContext<Self>) {
        let mut general = self.general();
        general.tabs_panel_width = tabs_panel::panel_width(width);
        if general != self.settings.general() {
            self.settings.set_general(general);
            ctx.notify();
        }
        if save {
            self.save_settings(ctx);
        }
    }

    /// Hides the tabs panel, or shows it again, and remembers which.
    ///
    /// What goes with the column when it goes is what goes with it when a
    /// section covers it — the tab list's menus, the search box and the
    /// keyboard it may have held, the row the pointer was over — because the
    /// reason is the same: a popup drawn by a list that is not on screen is
    /// one nobody can see and nobody can dismiss. A drag in progress is not
    /// among them; the chord cannot be pressed with a row in hand.
    fn set_tabs_panel_shown(&mut self, shown: bool, ctx: &mut ViewContext<Self>) {
        let mut general = self.general();
        if general.show_tabs_panel == shown {
            return;
        }
        general.show_tabs_panel = shown;
        if !shown {
            self.forget_the_tab_list(ctx);
        }
        self.set_general(general, ctx);
        self.sync_input_keys();
    }

    /// One pane's find bar, when the pane is open.
    pub(super) fn find(&self, pane: PaneId) -> Option<&PaneFind> {
        self.interactions.get(&pane).map(|state| &state.find)
    }

    /// The focused pane's find bar, when there is a focused pane.
    fn focused_find(&self) -> Option<&PaneFind> {
        self.tabs.focused_pane_id().and_then(|pane| self.find(pane))
    }

    /// Whether the keyboard is a find bar's rather than the pane's.
    ///
    /// The bar is over the focused pane, so this is the focused pane's bar and
    /// no other; every other clause is a thing that has taken the keyboard
    /// away from panes wholesale, and this shares them with
    /// [`Self::search_takes_keys`] so that a find bar and the tab search box
    /// cannot both believe they are being typed into.
    pub(super) fn find_takes_keys(&self) -> bool {
        // Not while a section of the sidebar is showing, which is when no
        // pane is: the bar is over a pane nobody can see, and Enter or
        // Shift-Enter aimed at the section in front of it would step a search
        // behind it.
        self.showing_section().is_none()
            && self.focused_find().is_some_and(PaneFind::is_open)
            && !self.panel.open
            && !self.a_popup_is_open()
            && !self.host.a_surface_is_up()
            && !self.search_takes_keys()
            && !self.changes_takes_keys()
            && !self.column_takes_keys()
    }

    /// Every place the focused pane\'s find query occurs in its output, in
    /// reading order — or nothing at all when the bar is empty or shut.
    ///
    /// Kept by the bar from frame to frame, a finished block at a time, and
    /// searched again only where the output has changed under it: see
    /// [`PaneFind::matches`]. That is the block list's answer. A pane drawing
    /// one grid has its matches searched off this thread instead, and gets the
    /// last answer that came back — see [`Self::grid_find_matches`].
    pub(super) fn find_matches(&self, pane: PaneId, app: &AppContext) -> Matches {
        let Some(find) = self.find(pane) else {
            return Matches::default();
        };
        if !find.is_open() {
            return Matches::default();
        }
        let query = find.query();
        // Filtering one block is not finding across them all: nothing is
        // highlighted, and there is nothing to step through.
        if query.is_empty() || find.filter().is_some() {
            return Matches::default();
        }
        // A changed query is a new search, and a new search starts at its
        // first match rather than at wherever the last one was stepped to.
        // Here, where the matches are counted, because the query lives in the
        // field and this is the one place that reads it back.
        find.follow_query(&query);
        if !self.draws_blocks(pane, app) {
            return self
                .terminal(pane, app)
                .and_then(|(_, snapshot)| self.grid_find_matches(pane, &snapshot))
                .map(Matches::over_grid)
                .unwrap_or_default();
        }
        let Some((snapshot, history)) = self.terminal_with_blocks(pane, app) else {
            return Matches::default();
        };
        find.matches(&history, &snapshot)
    }

    /// The matches a pane's grid search last found for what its bar holds now
    /// — empty for an empty query or a pattern that does not compile — or
    /// `None` while the answer to that is still on its way.
    ///
    /// The grid's text is mostly scrollback, behind the terminal's lock, so it
    /// is read and searched off this thread by [`Self::search_grid`] and kept
    /// on the pane's [`PaneFind`] until the grid or the question changes. See
    /// [`crate::pane_find`], "Over the grid". An answer found at another width
    /// than `snapshot`'s is no answer: a resize has folded the grid again.
    pub(super) fn grid_find_matches(
        &self,
        pane: PaneId,
        snapshot: &Snapshot,
    ) -> Option<Rc<Vec<crate::selection::Selection>>> {
        let find = self.find(pane).filter(|find| find.is_open())?;
        let query = find.query();
        if query.is_empty() || self.find_pattern_is_bad(pane) {
            return Some(Rc::default());
        }
        find.follow_query(&query);
        find.grid_matches(&query, snapshot.columns)
    }

    /// Whether a pane's find bar is over a grid whose answer for the query
    /// as it now reads has not come back yet.
    ///
    /// For the command line's `--find-output`, which has to wait for it before
    /// it can take a picture of what it found.
    pub(crate) fn grid_find_pending(&self, pane: PaneId, app: &AppContext) -> bool {
        !self.draws_blocks(pane, app)
            && self
                .terminal(pane, app)
                .is_some_and(|(_, snapshot)| self.grid_find_matches(pane, &snapshot).is_none())
    }

    /// Starts a search of a pane's grid for what its find bar holds, unless
    /// the last answer was to that very question or a search is already on
    /// its way — whose landing asks again, so the question is never left
    /// unanswered for having changed while it was out.
    ///
    /// Off this thread, because the grid's text is ten thousand lines of
    /// scrollback behind the lock the pty's reader parses under: it is read a
    /// [`GRID_PIECE`](crate::pane_find::GRID_PIECE) of rows per hold of the
    /// lock, and searched with the list's own walk. The rows are kept with the
    /// answer, so another question about the same picture — the next letter
    /// of a query, a switch flipped — searches them again without reading
    /// anything out of the emulator.
    ///
    /// Started wherever the question can change: the bar opening, a switch, a
    /// keystroke in the field, a repaint of the grid, which is what says the
    /// program has printed, and the pane coming back on screen.
    ///
    /// Only for a pane somebody can see. A bar left open over an agent in a
    /// tab behind this one, or in a window out of sight, would otherwise
    /// read its scrollback after every line it printed, for an answer nobody
    /// can see — and build the snapshot no publication builds for such a
    /// pane, on this thread. It is asked again when the pane is shown — see
    /// [`Self::search_grids_on_screen`] — and a search that set out before
    /// the pane went is not taken in when it comes back: see
    /// [`Self::grid_searched`].
    ///
    /// A grid whose text is unchanged is not read again — see
    /// [`PaneFind::carry_over`] — and one that changed under an answer already
    /// on screen is read after [`GRID_PAUSE`](crate::pane_find::GRID_PAUSE),
    /// so a program that prints or redraws without stopping has its
    /// scrollback read a few times a second rather than back to back. A
    /// question that changes during that pause takes the paused read's place
    /// and starts at once — see [`GridPause`](crate::pane_find::GridPause).
    fn search_grid(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(find) = self.find(pane).cloned() else {
            return;
        };
        if !find.is_open() || !self.pane_can_be_seen(pane) {
            return;
        }
        let Some((handle, snapshot)) = self.terminal(pane, ctx) else {
            return;
        };
        if pane_surface::of(&snapshot, Instant::now()).surface != Surface::Grid {
            // Back on its list of commands, which is searched as it is drawn:
            // the copy of the scrollback is let go, and the next grid is
            // another picture.
            find.forget_grid();
            return;
        }
        let query = find.query();
        if query.is_empty() || self.find_pattern_is_bad(pane) {
            return;
        }
        find.carry_over(&snapshot);
        let asked = crate::pane_find::GridAsk {
            query,
            options: find.options(),
            revision: snapshot.revision,
            columns: snapshot.columns,
        };
        if !find.ask_grid(&asked) {
            return;
        }
        let read = find.grid_rows(asked.revision);
        // The grid moved under an answer the bar is showing, rather than the
        // question changing: that answer stands while this one waits its turn
        // — unless the question changes meanwhile, and takes its place.
        let pause = (read.is_none() && find.grid_matches(&asked.query, asked.columns).is_some())
            .then(|| find.pause_grid());
        // The name the matches go by. One grid is one item, whatever it is
        // called, so any name will do as long as every match has the same one.
        let id = snapshot.live_block.id;
        let searching = ctx.background().spawn(async move {
            let rows = match read {
                Some(rows) => rows,
                None => {
                    if pause.is_some_and(|pause| !pause.wait(crate::pane_find::GRID_PAUSE)) {
                        // A changed question took this read's place, or the
                        // bar let go of it: nobody is waiting for it.
                        return None;
                    }
                    Arc::new(crate::pane_find::harvest_grid(
                        |first, last| handle.harvest_rows(first, last).0,
                        crate::pane_find::GRID_PIECE,
                    ))
                }
            };
            let matches = crate::pane_find::find_in_grid(&rows, id, &asked.query, asked.options);
            Some((asked, rows, matches))
        });
        ctx.spawn(searching, move |workspace, searched, ctx| {
            if let Some((asked, rows, matches)) = searched {
                workspace.grid_searched(pane, asked, snapshot, rows, matches, ctx);
            }
        })
        .detach();
    }

    /// Asks every find bar open over a grid on screen to search it again.
    ///
    /// For a pane coming back on screen — a tab switched to, a zoom let go of,
    /// a section closed, the window back in sight — whose repaints were not
    /// searched while it was hidden. A bar whose answer is still to the
    /// picture on screen asks nothing.
    fn search_grids_on_screen(&mut self, ctx: &mut ViewContext<Self>) {
        let open: Vec<PaneId> = self
            .interactions
            .iter()
            .filter(|(_, interaction)| interaction.find.is_open())
            .map(|(pane, _)| *pane)
            .collect();
        for pane in open {
            self.search_grid(pane, ctx);
        }
    }

    /// Takes in what a search of a pane's grid found, and brings the current
    /// match into view if the bar asked for that before there was one — or,
    /// for a pane nobody can see any more, lets the search go.
    fn grid_searched(
        &mut self,
        pane: PaneId,
        asked: crate::pane_find::GridAsk,
        read_for: Arc<Snapshot>,
        rows: Arc<crook_terminal::BlockRows>,
        matches: Vec<crate::selection::Selection>,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(find) = self.find(pane).cloned() else {
            return;
        };
        // Asked while somebody could see the pane, and back after the window
        // went out of sight or the tab was switched away: a read set out a
        // moment before waits out its pause and then reads the grid as it is
        // by then, with what was printed after the pane went. Taken in, the
        // bar would answer output nobody was there to see, once each time
        // the pane went. The pane coming back on screen asks again — see
        // `search_grids_on_screen` — so the answer is dropped rather than
        // kept for then, when the grid may have moved on from it too.
        if !self.pane_can_be_seen(pane) {
            find.drop_grid(&asked);
            return;
        }
        if !find.land_grid(asked, read_for, rows, matches) {
            return;
        }
        if find.take_reveal() {
            self.reveal_current_match(pane, &find, ctx);
        }
        // The grid may have printed, or the query changed, while this was out.
        self.search_grid(pane, ctx);
        ctx.notify();
    }

    /// Closes a pane's find bar when the pane has changed screens under it,
    /// and settles who has the keyboard now that the bar does not.
    ///
    /// A bar is about the screen it was opened over: a full-screen program
    /// starting would have Enter stolen from it by a bar left open from
    /// before, and one ending takes away the screen the bar was searching.
    /// The keyboard is the half that cannot be left for later. The bar took
    /// it from the composer, and nothing else gives it back: a prompt coming
    /// back under a bar that went away by itself would drop every key typed
    /// at it.
    ///
    /// Asked when the grid repaints, which is how a pane changes screens, and
    /// again by the frame, which may be drawn from the new screen before the
    /// repaint is heard.
    pub(super) fn close_find_over_another_screen(&self, pane: PaneId, snapshot: &Snapshot) {
        let Some(find) = self.find(pane) else {
            return;
        };
        if !find.is_open() || find.over_alt_screen() == snapshot.alt_screen {
            return;
        }
        find.close();
        self.sync_input_keys();
    }

    /// Brings the bar's current match into view — or, over a grid whose
    /// answer has not come back yet, asks for it to be brought there when it
    /// does.
    fn reveal_current_match(&self, pane: PaneId, find: &PaneFind, app: &AppContext) {
        let matches = self.find_matches(pane, app);
        if let Some(start) = find.clamped(matches.len()).and_then(|at| matches.start(at)) {
            self.scroll_find_into_view(pane, start, app);
        } else if self.grid_find_pending(pane, app) {
            find.reveal_when_found();
        }
    }

    /// The rows the find bar's filter keeps of the block it is filtering —
    /// every row before the block's output, and every row of each output
    /// line that holds the query — with how many output lines that keeps,
    /// out of how many there were: see
    /// [`LineMatcher::keep`](crate::selection::LineMatcher::keep). `None`
    /// while nothing is being filtered, or the query is empty or not a
    /// pattern: the block then shows all of itself.
    ///
    /// Remembered between frames for as long as nothing it was worked out
    /// from changes, since a block of fifty thousand lines is fifty thousand
    /// lines read for every frame drawn while the filter is up. The query is
    /// the one the bar's search compiled, [`PaneFind::matcher`], rather than
    /// compiled here: all this remembers is an answer, and a pattern that
    /// does not compile has none, so one compiled here was compiled again for
    /// every frame.
    pub(super) fn filtered_rows(
        &self,
        pane: PaneId,
        app: &AppContext,
    ) -> Option<(BlockId, Rc<Vec<usize>>, usize, usize)> {
        let find = self.find(pane).filter(|find| find.is_open())?;
        let block = find.filter()?;
        let query = find.query();
        if query.is_empty() {
            return None;
        }
        let options = find.options();
        let history = self.terminal_blocks(pane, app)?;
        let found = history.iter().find(|finished| finished.id == block)?;
        let rows = found.rows.rows();
        let key = (pane, block, query.clone(), options, rows);
        if let Some((held, kept, shown, total)) = self.filter_cache.borrow().as_ref()
            && *held == key
        {
            return Some((block, kept.clone(), *shown, *total));
        }
        let matcher = find.matcher()?;
        let filtered = matcher.keep(Rows::Stored(&found.rows), found.output_from.unwrap_or(0));
        let (shown, total) = (filtered.shown, filtered.lines);
        let kept = Rc::new(filtered.rows);
        *self.filter_cache.borrow_mut() = Some((key, kept.clone(), shown, total));
        Some((block, kept, shown, total))
    }

    /// Whether the find bar's query is a regular expression that does not
    /// compile, which the bar says rather than counting no results.
    ///
    /// Asked of the bar's own search, which compiled the query once when it
    /// started: see [`PaneFind::pattern_is_bad`].
    pub(super) fn find_pattern_is_bad(&self, pane: PaneId) -> bool {
        self.find(pane).is_some_and(PaneFind::pattern_is_bad)
    }

    /// Opens a pane's find bar with `query` already in it.
    ///
    /// For the command line's `--find-output`, which needs to put a picture of
    /// a search on screen with no person there to type one. It is the two
    /// things a person does — fill the field, press the chord — in order.
    pub(crate) fn open_find_with(
        &mut self,
        pane: PaneId,
        query: &str,
        ctx: &mut ViewContext<Self>,
    ) {
        if let Some(find) = self.find(pane) {
            find.input().edit(|editor| editor.set_text(query));
        }
        self.apply_find(pane, FindAction::Open, ctx);
    }

    /// Handles what a keystroke or a press did to a pane's find bar.
    fn apply_find(&mut self, pane: PaneId, action: FindAction, ctx: &mut ViewContext<Self>) {
        let Some(find) = self.find(pane).cloned() else {
            return;
        };
        match action {
            FindAction::Open => {
                // Over whatever the pane draws: the list of commands, or the
                // one grid — an agent past its first screenful, an ssh
                // session, a shell without the marks — whose scrollback is
                // searched with it. A full-screen program's grid as well, as
                // far as it goes: the alternate screen keeps no scrollback, so
                // what is searched is the screen the program drew, and the
                // field says so. The chord is `cmd-f` or `ctrl-shift-f`, never
                // a program's own `ctrl-f`. Only a pane with no shell has
                // nothing to search.
                let Some((_, snapshot)) = self.terminal(pane, ctx) else {
                    return;
                };
                find.open(snapshot.alt_screen);
                // Opening the bar is asking to type into it, so a comment
                // being typed in the Changes column lets go of the keyboard
                // and keeps its words.
                self.changes.focus_draft(false);
                // Come back onto a match if the query already found some, so
                // reopening a search shows where it left off rather than an
                // emphasised nothing.
                self.reveal_current_match(pane, &find, ctx);
            }
            FindAction::Close => {
                find.close();
            }
            FindAction::StopFiltering => {
                find.set_filter(None);
            }
            FindAction::ToggleCase | FindAction::ToggleRegex => {
                find.toggle(action == FindAction::ToggleRegex);
                // The first match of the search as it now reads, the way a
                // changed query lands on its first.
                self.reveal_current_match(pane, &find, ctx);
            }
            FindAction::Step { forward } => {
                let matches = self.find_matches(pane, ctx);
                let delta = if forward { 1 } else { -1 };
                if let Some(start) = find
                    .step(delta, matches.len())
                    .and_then(|at| matches.start(at))
                {
                    self.scroll_find_into_view(pane, start, ctx);
                } else if self.grid_find_pending(pane, ctx) {
                    // Enter pressed before the grid's answer came back: the
                    // match it lands on is the one to go to.
                    find.reveal_when_found();
                }
            }
            FindAction::Edited => {}
        }
        // Whatever changed the question, a grid answers it off this thread;
        // the list is searched as it is drawn, and this does nothing there.
        self.search_grid(pane, ctx);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Brings a match into view in the pane\'s block list, if it is not
    /// already.
    ///
    /// The match\'s own top row: `start` is the first cell of it, and a match
    /// on one line has its start and end on the same row. The line it is
    /// on is the block\'s offset in the list plus the block\'s top padding
    /// plus the row within it — the same arithmetic the height index is built
    /// from — and a third of a screen is left above it so it lands in the body
    /// of the viewport rather than jammed against its top edge.
    ///
    /// A grid is scrolled through the emulator's own history instead, the way
    /// the wheel and the paging chords scroll it, by the same rule: see
    /// [`crate::pane_find::scroll_to_show`].
    fn scroll_find_into_view(
        &self,
        pane: PaneId,
        start: crate::selection::Place,
        app: &AppContext,
    ) {
        if !self.draws_blocks(pane, app) {
            if let Some((handle, snapshot)) = self.terminal(pane, app)
                && let Some(lines) = crate::pane_find::scroll_to_show(&snapshot, start.row)
            {
                handle.scroll_lines(lines);
            }
            return;
        }
        let Some(view) = self.pane_blocks(pane) else {
            return;
        };
        let block = start.block;
        let Some((snapshot, history)) = self.terminal_with_blocks(pane, app) else {
            return;
        };
        let index = match history.iter().position(|finished| finished.id == block) {
            Some(index) => index,
            // The open block, whose id is the one the snapshot carries. Its
            // index is one past the last finished block.
            None if snapshot.live_block.id == block => history.len(),
            None => return,
        };
        let top_padding = super::block_list::padding_top(history.get(index).map(|block| &**block));
        let line =
            view.with_heights(|heights| heights.start(index)) + top_padding + start.row as f32;

        let offset = view.offset();
        let viewport = view.viewport();
        // Already in view: leave the list where it is, so stepping between two
        // matches a few lines apart does not lurch the whole screen.
        if line >= offset && line < offset + viewport {
            return;
        }
        let target = (line - viewport / 3.).max(0.);
        view.apply(ScrollCause::ToLine(target));
    }

    /// Whether the keyboard is the search box\'s rather than the pane\'s.
    ///
    /// The wish is [`SearchState::is_focused`]; this is the wish granted. Every
    /// other clause is a thing that has taken the keyboard away from the pane
    /// as well, so this is the one place where "the box is being typed into"
    /// and "the pane is being typed into" are settled against each other — and
    /// they are settled by asking one question, which is why they cannot both
    /// be true.
    ///
    /// A menu or a panel opening suspends the wish rather than ending it, so
    /// closing one a person opened by accident gives them back the box they
    /// were typing in. The Themes panel is in that list even though it no
    /// longer covers the box — it is a column beside the sidebar now — because
    /// it takes the keyboard whole while it is up, arrow keys and letters
    /// together; see [`Self::action_for`]. Leaving the section is the one
    /// thing that ends the wish, in [`Self::show_section`]: the box is gone,
    /// not covered.
    pub(super) fn search_takes_keys(&self) -> bool {
        self.panel_search.is_focused()
            && self.panel_search_is_showing()
            && !self.panel.open
            && !self.a_popup_is_open()
            && !self.host.a_surface_is_up()
    }

    /// A text field belonging to one section, made the first time it is drawn.
    ///
    /// The index it hands back is what an action carries, because
    /// [`WorkspaceAction`] is `Copy` and a field is named by two strings.
    pub(crate) fn field(&self, section: &str, name: &str) -> (usize, TextInput) {
        let mut fields = self.fields.borrow_mut();
        if let Some(index) = fields
            .iter()
            .position(|(owner, known, _)| owner == section && known == name)
        {
            return (index, fields[index].2.clone());
        }
        let input = TextInput::new();
        fields.push((section.to_owned(), name.to_owned(), input.clone()));
        let index = fields.len() - 1;
        drop(fields);

        // Told now rather than at the next `sync_input_keys`. A field is
        // registered while its section renders, which is *after* the change
        // that showed the section — so a field left to wait would be inert
        // until something else moved the focus, and the first thing typed
        // after switching sections would go nowhere.
        input.set_has_keys(
            self.section.as_deref() == Some(section)
                && self.field_with_keys().as_deref() == Some(name)
                && !self.changes_takes_keys()
                && !self.column_takes_keys(),
        );
        (index, input)
    }

    /// Moves the keyboard to one of them.
    fn focus_field(&self, index: usize) {
        let fields = self.fields.borrow();
        let Some((section, name, _)) = fields.get(index) else {
            return;
        };
        self.focused_field
            .borrow_mut()
            .insert(section.clone(), name.clone());
    }

    /// Which field of the section that is showing has the keyboard.
    ///
    /// The one pressed last, or the first that section drew — which is the
    /// only rule a person can predict with no focus ring to look at, and the
    /// only one that does not leave a section's single field inert until it is
    /// clicked.
    fn field_with_keys(&self) -> Option<String> {
        let showing = self.section.clone()?;
        let recorded = self.focused_field.borrow().get(&showing).cloned();
        recorded.or_else(|| {
            self.fields
                .borrow()
                .iter()
                .find(|(section, _, _)| *section == showing)
                .map(|(_, name, _)| name.clone())
        })
    }

    /// Empties every field, which is what leaving a section does.
    fn clear_fields(&self) {
        for (_, _, input) in self.fields.borrow().iter() {
            input.edit(crate::editor::Editor::clear);
        }
        self.focused_field.borrow_mut().clear();
    }

    /// The mouse state for one of the sidebar's section buttons, made the
    /// first time it is drawn.
    ///
    /// Keyed by the section's own key so that a plugin switched off and back
    /// on gets its state back rather than a neighbour's — the same rule the
    /// settings page's controls follow, for the same reason.
    pub(super) fn section_button(&self, key: &str) -> MouseStateHandle {
        self.section_buttons
            .borrow_mut()
            .entry(key.to_owned())
            .or_default()
            .clone()
    }

    /// Puts the list the way "Sort by recent activity" now says: sorted, or
    /// back in the order it was arranged in before it was.
    fn follow_the_sort_option(&mut self, ctx: &mut ViewContext<Self>) {
        self.sort_waits = false;
        let effect = if self.options.sort_by_activity {
            self.tabs.sort_by_activity()
        } else {
            self.tabs.restore_arrangement()
        };
        // Saved either way: whether an arrangement is being kept is in the
        // file too, and it changed even where no tab moved.
        self.reveal_row = true;
        self.save_session(ctx);
        if effect == TabEffect::Changed {
            ctx.notify();
        }
    }

    /// Records that something happened in `pane` a person would call news,
    /// and puts its tab where that leaves it in a list sorted by activity.
    /// See [`AgentSession::last_activity`] for what counts.
    ///
    /// Recorded whether or not the list is sorted, so that switching the
    /// sort on orders the tabs by what has happened and not by what happens
    /// next.
    fn touch(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(open) = self.tabs.pane_mut(pane) else {
            return;
        };
        open.session_mut().touch(SystemTime::now());
        if self.options.sort_by_activity {
            // The row's time changed, whether or not the row moved.
            ctx.notify();
        }
        self.keep_sorted(ctx);
    }

    /// Sorts the list by activity again, when it is kept that way and
    /// nobody's hand is on it.
    ///
    /// **Never under the pointer.** News arrives when it arrives, and a row
    /// that moved the moment an agent somewhere finished would put another
    /// tab under a press already on its way down — and its close button
    /// under one aimed at a close button. So a sort that comes due while the
    /// pointer is on a row waits for it to leave, and one that comes due
    /// while a row is being carried waits for the drop: a drag in a sorted
    /// list still says which group a tab is in and which pinned tab is
    /// first, and the sort decides the rest once the hand lets go.
    ///
    /// The session is saved when a tab moved, since the file keeps the order
    /// — and with it each pane's time, which is otherwise written only when
    /// something else saves.
    fn keep_sorted(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.options.sort_by_activity {
            return;
        }
        if self.panel_drag.carrying().is_some() {
            // The drop is the list's own business and says nothing here, so
            // this asks again rather than waiting to be told.
            if !std::mem::replace(&mut self.sort_waits, true) {
                Self::wake_at(Instant::now() + SORT_SETTLE, ctx, |workspace, ctx| {
                    workspace.sort_waits = false;
                    workspace.keep_sorted(ctx);
                });
            }
            return;
        }
        if self.pointer_is_on_the_list() {
            self.sort_waits = true;
            return;
        }
        self.sort_waits = false;
        // Asked before the rows move: a row somebody scrolled away from is
        // not one to scroll back to because another tab had news.
        let in_view = self.focused_row_is_in_view();
        if self.tabs.sort_by_activity() == TabEffect::Changed {
            self.reveal_row = in_view;
            self.save_session(ctx);
            ctx.notify();
        }
    }

    /// Whether the focused pane's row was inside the list when the last
    /// frame drew it. A row no frame has drawn is not.
    fn focused_row_is_in_view(&self) -> bool {
        let Some(row) = self
            .tabs
            .focused_pane_id()
            .and_then(|pane| self.panel_rows.get(pane))
        else {
            return false;
        };
        let scroll = self.panel_scroll.lock();
        tabs_panel::geometry::scroll_for(row, scroll.offset(), scroll.viewport()).is_none()
    }

    /// Whether the pointer is on one of the list's rows, as far as the rows
    /// have said. A row that closed under it never said the pointer left.
    fn pointer_is_on_the_list(&self) -> bool {
        self.pointer_row
            .is_some_and(|pane| self.tabs.pane(pane).is_some())
    }

    /// Brings the focused pane's row into view in the tabs panel.
    ///
    /// The gap that used to be written down in `tabs_panel`'s module docs:
    /// selecting a tab from the keyboard moved the selection whether or not
    /// its row was on screen. What it needed was a scrollable that can be told
    /// to make a particular child visible, and what that needs is somewhere
    /// for the children to say where they ended up — which is
    /// [`RowGeometry`].
    ///
    /// Against the row boxes the *last* frame recorded, which is right: the
    /// rows do not move when the selection does, so a frame that has not been
    /// drawn yet would report the same offsets. A row that was never drawn —
    /// the first selection of a session, before any frame — scrolls nowhere,
    /// and the next selection finds it. A sort does move the rows, which is
    /// why one asks for this again after its frame: see [`Self::reveal_row`].
    ///
    /// Answers whether the list was scrolled.
    fn scroll_row_into_view(&self) -> bool {
        // Never under a hand that is carrying a row. Every step of a drag is a
        // strip action, so this would run on every one of them — and the row
        // it scrolls to is the row being carried, whose slot is wherever the
        // last step put it. The list would chase the hand down the panel at
        // whatever rate the mouse reports, which is a list that scrolls to its
        // own end because somebody dragged a tab a little too far.
        if self.panel_drag.carrying().is_some() {
            return false;
        }
        let Some(pane) = self.tabs.focused_pane_id() else {
            return false;
        };
        let Some(row) = self.panel_rows.get(pane) else {
            return false;
        };

        let mut scroll = self.panel_scroll.lock();
        if let Some(offset) =
            tabs_panel::geometry::scroll_for(row, scroll.offset(), scroll.viewport())
        {
            scroll.scroll_to(offset);
            return true;
        }
        false
    }

    /// Whether the sidebar is showing the settings.
    pub fn is_settings_page_open(&self) -> bool {
        self.showing_section().is_some()
            && self.showing_section() == self.host.sidebar_section_id(SETTINGS_SECTION)
    }

    /// Shows the settings, at `page`, for a run that was asked to start there.
    ///
    /// The same two steps a click on the sidebar's button and a click on the
    /// rail take, in that order, so a snapshot of the page is a snapshot of
    /// the real thing rather than of a second code path.
    pub fn open_settings_page(&mut self, page: Option<PageId>, ctx: &mut ViewContext<Self>) {
        if let Some(page) = page {
            self.apply_settings(SettingsAction::Select(page), ctx);
        }
        let settings = self.host.sidebar_section_id(SETTINGS_SECTION);
        self.show_section(settings, ctx);
    }

    /// The section whose button says `title`, however it is spelled.
    ///
    /// The title rather than the key, because the title is what is written on
    /// the button and the key is `owner/entry` — nobody types that.
    pub fn section_named(&self, title: &str) -> Option<SectionId> {
        self.host
            .sidebar_sections()
            .into_iter()
            .find(|(_, name, _)| name.eq_ignore_ascii_case(title))
            .map(|(id, _, _)| id)
    }

    /// Shows one section of the sidebar, or the tabs.
    pub fn show_section(&mut self, section: Option<SectionId>, ctx: &mut ViewContext<Self>) {
        let key = section.and_then(|id| self.host.sidebar_section_key(id).map(str::to_owned));
        if self.section == key {
            return;
        }
        self.section = key;
        // Tabs that were up over a narrow window's work were the way to this
        // section's button, and not something to find floating there again
        // on the way back. Everything else they held goes below, with the
        // rest of what the list held.
        self.tabs_drawer_open = false;
        // The menu is a popup about the tab list and it is drawn *inside* the
        // tab list, so a section covering the list takes it off screen. Left
        // open it would be a menu nobody can see and nobody can dismiss —
        // which is what `--menu --section` used to leave behind.
        self.close_menu();
        // Whatever was being recorded was being recorded on a page that is
        // about to stop being drawn. See [`Self::record`].
        self.recording.borrow_mut().take();
        // And the menu on a block, for exactly the same reason: it is drawn
        // inside the pane the section is about to cover.
        self.close_block_menu(ctx);
        // And a tab's context menu, which is the third of them and the one
        // that was missed. It is drawn by a *row* of the tab list — the one
        // call to `tab_context_menu::render` is in `tabs_panel::row` — so a
        // section covering the list stops it being painted while it goes on
        // being open: a popup nobody can see, holding the keyboard away from
        // every pane through `a_popup_is_open`, with Escape as the only way
        // out and no reason to think of pressing it. Its submenu goes too,
        // because `close_tab_context_menu` takes that down first.
        self.close_tab_context_menu(ctx);
        // The sidebar and the window are both about to be replaced, so every
        // control the pointer was on is about to stop existing without ever
        // seeing a hover-out — and a field on the section being left must not
        // go on holding the keyboard.
        self.forget_section_state();
        self.clear_fields();
        // Coming back to a section starts in its box, as arriving at it the
        // first time does.
        for focus in self.page.every_focus() {
            focus.put(Place::Search);
        }
        // The panel's box goes with them, and for the same reason: it filters
        // a list that is about to be replaced, and coming back to the tabs to
        // find four of forty is a sidebar that reads as broken rather than as
        // filtered. The keyboard goes back with it, because a person who
        // clicked their way out of the box was finished with it — anything
        // that merely covers it is handled by `search_takes_keys` instead.
        self.panel_search.clear();
        self.panel_search.set_focused(false);
        // A comment being typed in the Changes column keeps its words and
        // lets go of the keyboard, because the section a person just chose
        // is where they mean to type: its first field has the keyboard as
        // soon as it is drawn, see `field_with_keys`.
        self.changes.focus_draft(false);
        self.sync_input_keys();
        // The settings re-read the keybindings file while they are showing;
        // a chain already running carries on and stops itself when the
        // section is left.
        if !self.watching_keybindings {
            self.watch_keybindings(ctx);
        }
        // Asked afresh each time the page is shown, since it is the system's
        // and another terminal may have taken it since.
        if self.settings_are_showing() {
            self.agents_page_shown(ctx);
            self.ask_default_terminal(ctx);
            // And whether the desktop asks for less motion, for the same
            // reason: it may have been switched since, and a person who just
            // did is likely to come here to see whether Crook heard.
            self.ask_the_desktop_about_motion(ctx);
        }
        // Back to the tabs: a find bar over a grid there has not searched what
        // it printed while the section covered it.
        self.search_grids_on_screen(ctx);
        ctx.notify();
    }

    /// Asks the system, on the pool, whether Crook is its terminal. Never from
    /// a test, whose answer would be the machine's running the suite.
    fn ask_default_terminal(&self, ctx: &mut ViewContext<Self>) {
        if cfg!(test) {
            return;
        }
        let asking = ctx
            .background()
            .spawn(async move { crate::default_terminal::is_default() });
        ctx.spawn(asking, |workspace, answer, ctx| {
            workspace.adopt_default_terminal(answer, ctx);
        })
        .detach();
    }

    /// Whether Crook is the terminal the system opens, as last asked.
    pub fn default_terminal(&self) -> Option<bool> {
        self.default_terminal
    }

    /// Takes the system's answer to [`Self::default_terminal`].
    pub(crate) fn adopt_default_terminal(
        &mut self,
        answer: Option<bool>,
        ctx: &mut ViewContext<Self>,
    ) {
        if self.default_terminal != answer {
            self.default_terminal = answer;
            ctx.notify();
        }
    }

    /// Why the system refused the last switch of Open at login, while the
    /// row says so.
    pub fn login_item_refused(&self) -> Option<&str> {
        self.login_item_refused.as_deref()
    }

    /// Takes the system's answer to the `asked`th switch of Open at login:
    /// `None` for a press a later one overtook before it was written, which
    /// wrote nothing and so has nothing to say.
    ///
    /// A refusal of the last press puts the switch on what the entry on disk
    /// holds, and saves that; the row says why until the next press. That is
    /// not always where the switch was one press ago: the press before may
    /// have been overtaken and never written, or refused too, and then the
    /// entry holds whatever the last write the system took left there — see
    /// [`LoginEntry`]. When that is what the refused press asked for, the
    /// switch stays where it was pressed and the row still says why the
    /// press itself did not land. An answer to an earlier press is the log's
    /// alone: the presses are written in order, so the last one's write lands
    /// after it, and its own answer is the one that says what is on disk.
    fn adopt_login_item(
        &mut self,
        asked: u64,
        applied: Option<Result<(), String>>,
        ctx: &mut ViewContext<Self>,
    ) {
        #[cfg(test)]
        {
            self.login_items_answered += 1;
        }
        let Some(Err(why)) = applied else {
            return;
        };
        log::warn!("could not change the login item: {why}");
        if !self.login_entry.writes.is_last(asked) {
            return;
        }
        let mut general = self.general();
        let enabled = general.open_at_login;
        general.open_at_login = self.login_entry.holds();
        self.set_general(general, ctx);
        self.login_item_refused = Some(match enabled {
            true => format!("Could not be switched on: {why}"),
            false => format!("Could not be switched off: {why}"),
        });
        ctx.notify();
    }

    /// Records where the window is on the desktop and what it is doing,
    /// which the session file carries so that the next window opens there:
    /// the place, the size it goes back to, maximised and fullscreen.
    ///
    /// Told by the windowing layer as the window opens and after each batch of
    /// events that moved or resized it, and saved only when it changed, since
    /// a move or a resize moves no tab and the file was otherwise written as
    /// of the last tab action. Coalesced like every session save: of the saves
    /// a drag asks for while one is being written, only the last is written.
    pub fn window_placed(
        &mut self,
        placement: crate::session::Placement,
        ctx: &mut ViewContext<Self>,
    ) {
        if self.window_placement == Some(placement) {
            return;
        }
        self.window_placement = Some(placement);
        self.save_session(ctx);
    }

    /// Which section the sidebar is showing, if it is not showing the tabs.
    pub fn showing_section(&self) -> Option<SectionId> {
        self.section
            .as_deref()
            .and_then(|key| self.host.sidebar_section_id(key))
    }

    /// Drops what the section being left was holding.
    fn forget_section_state(&mut self) {
        self.hovered_row = None;
        self.pointer_row = None;
        self.page.forget_hover_state();
        for interaction in self.interactions.values() {
            interaction.chip.lock().reset_interaction_state();
            interaction.close.lock().reset_interaction_state();
            interaction.body.lock().reset_interaction_state();
        }
        for chrome in self.tab_chrome.values() {
            chrome.container.lock().reset_interaction_state();
            chrome.header.lock().reset_interaction_state();
        }
    }

    /// What is in the settings page's search box, for a test to read back.
    #[cfg(test)]
    pub fn settings_search_text(&self) -> String {
        self.field(SETTINGS_SECTION, "search")
            .1
            .editor()
            .text()
            .to_owned()
    }

    /// What is in the panel's search box, for a test to read back.
    #[cfg(test)]
    pub fn panel_search_text(&self) -> String {
        self.panel_search.input().editor().text().to_owned()
    }

    /// Types `query` into the settings page's search box, for a run that was
    /// asked to start with something searched for.
    ///
    /// Straight into the editor rather than through a keystroke each: what the
    /// box does with a keystroke is insert a character, and a snapshot wants
    /// the state that leaves rather than the path to it.
    pub fn type_into_settings_search(&mut self, query: &str, ctx: &mut ViewContext<Self>) {
        self.field(SETTINGS_SECTION, "search")
            .1
            .edit(|editor| editor.set_text(query));
        ctx.notify();
    }

    /// Types `query` into the search box of the section that is showing —
    /// the Store's, the Plugins page's — for a run that named the section.
    ///
    /// Every section with a box calls its field `search`, which is what makes
    /// one flag serve all of them; a section with none gets a field nothing
    /// draws, which is a query nobody sees rather than a refusal to start.
    pub fn type_into_section_search(&mut self, query: &str, ctx: &mut ViewContext<Self>) {
        let Some(section) = self.section.clone() else {
            return;
        };
        self.field(&section, "search")
            .1
            .edit(|editor| editor.set_text(query));
        ctx.notify();
    }

    /// Types `query` into the panel's search box, for a run that was told to.
    ///
    /// With the keyboard in it, unlike the settings page's: that box has the
    /// keyboard by virtue of its section being on screen, and this one only
    /// ever has it because somebody put it there — a snapshot of a filtered
    /// list with an unfocused box would be a picture of a state that cannot
    /// happen.
    pub fn type_into_panel_search(&mut self, query: &str, ctx: &mut ViewContext<Self>) {
        self.show_section(None, ctx);
        self.panel_search
            .input()
            .edit(|editor| editor.set_text(query));
        self.panel_search.set_focused(true);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Opening and closing the context menu a tab's secondary press opens.
    ///
    /// Its *entries* land nowhere near here: each is a named action belonging
    /// to the plugin that contributed it, and reaches
    /// [`run_action`](Self::run_action) like a palette row or a chord.
    fn apply_tab_menu(&mut self, action: TabMenuAction, ctx: &mut ViewContext<Self>) {
        match action {
            TabMenuAction::Open { tab, pane } => self.open_tab_context_menu(tab, pane, ctx),
            TabMenuAction::MoveSelection(by) => {
                if self.tab_context_menu.move_selection(by) {
                    ctx.notify();
                }
            }
            TabMenuAction::RunSelected => {
                // The entry's own action, which is the one its press
                // dispatches: there is exactly one path from a row to what it
                // does, and the keyboard takes it rather than a copy.
                if let Some(action) = self.tab_context_menu.selected_action() {
                    self.handle_action(&action, ctx);
                }
            }
            TabMenuAction::Close => self.close_tab_context_menu(ctx),
            TabMenuAction::ToggleExplanation => self.toggle_status_explanation(ctx),
        }
    }

    /// Hangs the panel saying why the row's dot is what it is off the menu,
    /// or takes it down.
    ///
    /// Off the menu rather than in place of it, because the panel is
    /// read-only and the menu is still the thing a person is in: Escape
    /// takes the panel down and leaves the menu standing, the way the
    /// worktree list's Escape does, and the worktree list gives way to it
    /// because the two hang off the same corner.
    fn toggle_status_explanation(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.tab_context_menu.is_open() {
            return;
        }
        let showing = !self.tab_context_menu.explaining;
        if showing {
            self.close_tab_menu(ctx);
        }
        self.tab_context_menu.explaining = showing;
        ctx.notify();
    }

    /// Puts the menu up on a row, taking down whatever else was up.
    ///
    /// Pressing again on the row whose menu is already showing closes it. In
    /// practice the modal underlay gets that press first and dismisses on it;
    /// this is what makes the toggle right anyway, for the keyboard and for
    /// anything else that dispatches the action.
    fn open_tab_context_menu(&mut self, tab: TabId, pane: PaneId, ctx: &mut ViewContext<Self>) {
        // A menu with nothing in it is worse than no menu: it is a popup that
        // takes the keyboard away from the pane under it to show a person an
        // empty box. Every entry belongs to a plugin and every plugin can be
        // switched off on the Plugins page, so this is reachable — and the
        // answer is the one the worktree menu already gave for a tab with
        // nothing to say, which is that the gesture does nothing.
        if self
            .host
            .slots()
            .is_empty(crate::plugins::tabs::TAB_MENU_ENTRIES)
        {
            return;
        }
        // And never on a row the panel is not drawing. The popup is built by
        // the row it hangs off — `tabs_panel::row` is the one caller of
        // `tab_context_menu::render` — so a menu opened on a tab whose section
        // is covering the list, whose column is hidden, whose group is folded
        // away or whose row the search filtered out, is state nothing paints:
        // a popup that takes the keyboard from every pane through
        // `a_popup_is_open` and can only be left by an Escape nobody has a
        // reason to press. A pointer cannot ask for that, because the press it
        // asks with lands on the row; the palette can, and does.
        if !self.panel_draws_row(pane, ctx) {
            return;
        }
        if self.tab_context_menu.pane == Some(pane) {
            self.close_tab_context_menu(ctx);
            return;
        }
        self.show_tab_context_menu(tab, pane, ctx);
    }

    /// Whether the tab panel is drawing a row for this pane right now.
    ///
    /// Two questions in one, because a popup anchored to a row needs both
    /// answered the same way: the tab list has to be on screen — the section
    /// showing, and the column not hidden — and the pane has to be one of the
    /// rows that list builds, which a tab folded into its group is not, and
    /// neither is one the search box filtered out.
    ///
    /// The search box is asked as well, because a filtered-out row is not
    /// built and a menu opened on one would be drawn by nothing. Asked here,
    /// before the menu opens, and not again while it is up: the query is
    /// fixed while the menu holds the keyboard, but what it matches is not —
    /// a status word, a title, a directory or a branch can move on its own —
    /// so the list goes on building the row a menu is open on whatever the
    /// query says. See [`tabs_panel::builds_row`].
    pub(crate) fn panel_draws_row(&self, pane: PaneId, app: &AppContext) -> bool {
        self.section.is_none()
            && self.tabs_panel_is_showing()
            && tabs_panel::builds_row(self, app, pane)
    }

    /// Puts it up without the toggle.
    ///
    /// What [`open_tab_menu`](Self::open_tab_menu) calls, because a submenu
    /// implies the menu it hangs off: the worktree list is drawn *inside* this
    /// popup, so a worktree menu asked for on its own — by the entry, by the
    /// keyboard, or by `--worktree-menu` on the command line — would otherwise
    /// be state nothing paints.
    ///
    /// It asks nothing about the row. Its callers ask
    /// [`panel_draws_row`](Self::panel_draws_row) first, all but the snapshot
    /// flag's, which is told what to photograph.
    fn show_tab_context_menu(&mut self, tab: TabId, pane: PaneId, ctx: &mut ViewContext<Self>) {
        // Two popups are never up at once. See `a_popup_is_open`.
        self.close_menu();
        self.close_tab_menu(ctx);

        self.tab_context_menu.tab = Some(tab);
        self.tab_context_menu.pane = Some(pane);
        self.tab_context_menu.explaining = false;
        self.tab_context_menu.scroll.lock().scroll_to_top();
        self.tab_context_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes it down, and the submenu with it.
    ///
    /// The submenu goes because it is *inside* this popup: a worktree list
    /// left open over a menu that is no longer there would be a column hanging
    /// off nothing, and there is no gesture that could reach it.
    pub(crate) fn close_tab_context_menu(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.tab_context_menu.is_open() {
            return;
        }
        self.close_tab_menu(ctx);
        self.tab_context_menu.tab = None;
        self.tab_context_menu.pane = None;
        self.tab_context_menu.explaining = false;
        self.tab_context_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Everything the menu on a tab does.
    ///
    /// Every arm that asks git anything does it on the background pool and
    /// lands the answer through `ctx.spawn`. Nothing here blocks the thread
    /// that draws — the rule the git layer is built on — which is why the menu
    /// has a state for "reading" at all.
    fn apply_worktree(&mut self, action: WorktreeAction, ctx: &mut ViewContext<Self>) {
        match action {
            WorktreeAction::OpenMenu(tab) => self.open_tab_menu(tab, ctx),
            WorktreeAction::CloseMenu => self.close_tab_menu(ctx),

            WorktreeAction::Show(index) => {
                let Some(worktree) = self.tab_menu.worktrees().get(index) else {
                    return;
                };
                let path = worktree.path.clone();
                // By the same longest-match rule the badges use, and for the
                // same reason: a linked worktree is very often *inside* the
                // main checkout — Crook's own are — so a tab in the nested one
                // is under both paths, and a plain prefix would have the main
                // checkout's row bring forward a tab that is somewhere else
                // entirely.
                let worktrees = self.tab_menu.worktrees();
                let existing = self
                    .pane_directories()
                    .into_iter()
                    .find(|(_, directory)| {
                        super::tab_menu::holding(worktrees, Some(directory)) == Some(index)
                    })
                    .map(|(pane, _)| pane);

                let opened_on = self.tab_menu.tab;
                self.close_tab_menu(ctx);
                match existing {
                    // Already open: bring it forward rather than opening a
                    // second pane on the same checkout. Two agents in one
                    // worktree is the thing this whole feature exists to stop.
                    // By pane, because that is where a checkout lives now, and
                    // focusing one activates the tab holding it.
                    Some(pane) => {
                        self.apply(TabAction::FocusPane(pane), ctx);
                    }
                    // Beside the tab that asked, so the branch keeps the
                    // company of the checkout it came from.
                    None => match opened_on {
                        Some(tab) => {
                            self.open_tab_in_group_of(tab, path, ctx);
                        }
                        None => {
                            self.open_tab_in(path, ctx);
                        }
                    },
                }
            }

            WorktreeAction::StartCreating => self.start_creating(false, ctx),
            WorktreeAction::Create => self.create_worktree(false, ctx),
            WorktreeAction::Start => self.create_worktree(true, ctx),
            WorktreeAction::CheckOutExisting => {
                if self.tab_menu.mode == WorktreeMode::Creating
                    && let Some(branch) = self.tab_menu.existing_branch().map(str::to_owned)
                {
                    self.check_out_worktree(branch, ctx);
                }
            }
            WorktreeAction::NewTask(tab) => {
                // Not a toggle, which is what opening the menu on the tab it
                // is already up on would be: the palette asked for the
                // creator, and a menu taken down is not that.
                if self.tab_menu.tab != Some(tab) {
                    self.open_tab_menu(tab, ctx);
                }
                if self.tab_menu.tab != Some(tab) {
                    return;
                }
                // Not over a face that is waiting on git or asking something
                // else. A checkout in flight closes whatever creator is up
                // when it lands, and would take a task typed into this one
                // with it; a removal's answer, a count or a sweep lands on
                // the face that asked, and Escape on a sweep is its Stop. The
                // palette is a way into the creator, not out of a question.
                if self.tab_menu.working
                    || !matches!(
                        self.tab_menu.mode,
                        WorktreeMode::Listing | WorktreeMode::Creating
                    )
                {
                    return;
                }
                match self.tab_menu.contents {
                    Contents::Ready(_) => self.start_creating(true, ctx),
                    // Into the creator the moment the read lands; see
                    // `open_tab_menu`.
                    Contents::Reading => self.tab_menu.task = true,
                    // The list says why, which is all there is to say.
                    Contents::Failed(_) => {}
                }
            }
            WorktreeAction::PickAgent(index) => {
                if self.tab_menu.mode == WorktreeMode::Creating
                    && index <= self.tab_menu.agents.len()
                    && self.tab_menu.agent != index
                {
                    self.tab_menu.agent = index;
                    // A press on a row: the keyboard goes where the letters
                    // are wanted next — the prompt that has just appeared, or
                    // the name, since "Shell only" asks for nothing else.
                    self.tab_menu.field = if self.tab_menu.asks_for_a_prompt() {
                        CreatorField::Agent
                    } else {
                        CreatorField::Branch
                    };
                    self.agent_picked(ctx);
                }
            }
            WorktreeAction::MoveAgent(by) => {
                if self.tab_menu.mode == WorktreeMode::Creating && self.tab_menu.move_agent(by) {
                    // The arrows: the keyboard stays on the list it is
                    // walking, "Shell only" included, so that the next arrow
                    // walks it back.
                    self.tab_menu.field = CreatorField::Agent;
                    self.agent_picked(ctx);
                }
            }
            WorktreeAction::Focus(field) => {
                let field = match field {
                    CreatorField::Agent if self.tab_menu.agents.is_empty() => CreatorField::Branch,
                    field => field,
                };
                if self.tab_menu.mode == WorktreeMode::Creating && self.tab_menu.field != field {
                    self.tab_menu.field = field;
                    self.sync_input_keys();
                    ctx.notify();
                }
            }
            WorktreeAction::SwitchField => {
                if self.tab_menu.mode == WorktreeMode::Creating && !self.tab_menu.agents.is_empty()
                {
                    self.tab_menu.field = match self.tab_menu.field {
                        CreatorField::Branch => CreatorField::Agent,
                        CreatorField::Agent => CreatorField::Branch,
                    };
                    self.sync_input_keys();
                    ctx.notify();
                }
            }
            WorktreeAction::PromptEdited => {
                if self.tab_menu.mode == WorktreeMode::Creating {
                    self.follow_prompt();
                    ctx.notify();
                }
            }
            WorktreeAction::PickBase(index) => {
                if self.tab_menu.mode == WorktreeMode::Creating
                    && index < self.tab_menu.bases.len()
                    && self.tab_menu.base != index
                {
                    self.tab_menu.base = index;
                    ctx.notify();
                }
            }
            WorktreeAction::MoveBase(by) => {
                if self.tab_menu.mode == WorktreeMode::Creating && self.tab_menu.move_base(by) {
                    ctx.notify();
                }
            }
            WorktreeAction::AskRemove(index) => self.ask_about_removing(index, ctx),
            WorktreeAction::Remove { force } => self.remove_worktree(force, ctx),
            WorktreeAction::MoveSelection(by) => {
                if self.tab_menu.move_selection(by) {
                    ctx.notify();
                }
            }
            WorktreeAction::ShowSelected => {
                if let Some(index) = self.tab_menu.selected {
                    self.apply_worktree(WorktreeAction::Show(index), ctx);
                }
            }
            WorktreeAction::AskRemoveSelected => {
                // Only where the × would be. A pointer cannot ask about a
                // checkout that is not free, because no × is drawn on it, and
                // a key that could would open a question git is certain to
                // refuse. Asked through `free_checkouts` rather than through a
                // second reading of the same four conditions, which is the
                // rule that file states: the × and the sweep mean one thing by
                // "free" and so must this.
                let free = super::tab_menu::free_checkouts(self);
                let index = self.tab_menu.selected.filter(|index| {
                    self.tab_menu
                        .worktrees()
                        .get(*index)
                        .is_some_and(|worktree| free.iter().any(|(path, _)| *path == worktree.path))
                });
                if let Some(index) = index {
                    self.apply_worktree(WorktreeAction::AskRemove(index), ctx);
                }
            }
            WorktreeAction::AskTidy => {
                let free = super::tab_menu::free_checkouts(self);
                self.ask_about_tidying(free, ctx);
            }
            WorktreeAction::AskTidyLanded => {
                let landed = super::tab_menu::landed_checkouts(self);
                self.ask_about_tidying(landed, ctx);
            }
            WorktreeAction::Tidy => self.tidy_worktrees(ctx),
            WorktreeAction::AskDeleteLanded => {
                let going = super::tab_menu::deletable_branches(&self.tab_menu);
                if going.is_empty() {
                    return;
                }
                self.tab_menu.next_epoch();
                self.tab_menu.mode = WorktreeMode::Pruning;
                self.tab_menu.pruning = Pruning::of(going);
                self.tab_menu.problem = None;
                self.tab_menu.forget_hover_state();
                ctx.notify();
            }
            WorktreeAction::DeleteLanded => self.delete_landed_branches(ctx),
            WorktreeAction::AskFinish { pane, discard } => {
                self.ask_about_finishing(pane, discard, ctx);
            }
            WorktreeAction::Finish => self.finish_task(false, ctx),
            WorktreeAction::Discard => self.finish_task(true, ctx),
            // Where the button is drawn and nowhere else: under the sentence
            // that offered it, on the list. The menu stays up, since a file
            // manager that opened behind the window is a press somebody will
            // want to make again.
            WorktreeAction::ShowLeftBehind => {
                if self.tab_menu.mode == WorktreeMode::Listing
                    && let Some(folder) = self.tab_menu.left_behind()
                {
                    crate::browser::open_folder(folder);
                }
            }
            WorktreeAction::ReviewDiscard => {
                // Only from Discard's first question, and only once it has
                // something to say: the second names what the first could
                // only count — and names it as the checkout holds it now,
                // which is why it is looked at again first.
                if self.tab_menu.mode
                    == (WorktreeMode::Finishing {
                        discard: true,
                        losing: false,
                    })
                    && let Finishing::Ready(plan) = &self.tab_menu.finishing
                    && super::finish::refusal(self, plan, true).is_none()
                {
                    self.look_at_the_task_again(Again::Review, ctx);
                }
            }

            WorktreeAction::Cancel => {
                // A sweep that is removing is not walked back to the list,
                // because the list would be wrong: some of what it showed is
                // gone and one more is going. It is told to stop after the
                // one in flight, and the chain re-reads the list when that
                // one has gone. See `remove_next`.
                if self.tab_menu.mode == WorktreeMode::Tidying
                    && let Sweep::Removing { stopping, .. } = &mut self.tab_menu.sweep
                {
                    if !*stopping {
                        *stopping = true;
                        self.tab_menu.forget_hover_state();
                        ctx.notify();
                    }
                    return;
                }

                // One step back from a question about a task is the menu
                // it was asked from — the tab's own, not the worktree list —
                // and from Discard's second question it is its first.
                if let WorktreeMode::Finishing { discard, losing } = self.tab_menu.mode {
                    // A press being checked is a press taken back, and the
                    // question it was about is the one showing again. Its
                    // look lands nowhere: it was asked of this question on
                    // this step, and both change below.
                    if let Finishing::Checking(plan) = &self.tab_menu.finishing {
                        self.tab_menu.finishing = Finishing::Ready(plan.clone());
                    }
                    if losing {
                        self.tab_menu.mode = WorktreeMode::Finishing {
                            discard,
                            losing: false,
                        };
                        self.tab_menu.forget_hover_state();
                        ctx.notify();
                    } else {
                        self.close_tab_menu(ctx);
                    }
                    return;
                }

                // A new question, so that whatever the old one was still
                // waiting on — a count, a look inside each checkout — lands
                // nowhere and, for the chains, asks git for nothing more.
                self.tab_menu.next_epoch();
                self.tab_menu.mode = WorktreeMode::Listing;
                self.tab_menu.problem = None;
                self.tab_menu.forget_hover_state();
                self.sync_input_keys();
                ctx.notify();
            }
        }
    }

    /// Puts the menu into its creator: a name nothing is using, the tab's own
    /// `HEAD` to start from, and — for a task — the first agent found, with the
    /// keyboard in its prompt.
    fn start_creating(&mut self, task: bool, ctx: &mut ViewContext<Self>) {
        // Not until the repository has been read. The name offered has to be
        // one no existing worktree is using, and where the checkout goes is
        // derived from what the repository is called — both of which are
        // answers the list carries. Opening the creator over a list that had
        // not arrived would offer a name chosen against nothing and then
        // refuse to use it.
        if !matches!(self.tab_menu.contents, Contents::Ready(_)) {
            return;
        }

        // "Shell only" from the tab's own entry, which is the creator it was
        // before it could start anything; the first agent found from "New
        // task…", which is a request for one. Never a pick left over from the
        // last time, for the reason the base below is not one.
        self.tab_menu.agent = usize::from(task && !self.tab_menu.agents.is_empty());
        self.tab_menu.field = if self.tab_menu.asks_for_a_prompt() {
            CreatorField::Agent
        } else {
            CreatorField::Branch
        };
        // A prompt from the last task is somebody else's sentence now.
        if let Some(prompt) = self.worktree_prompt() {
            prompt.edit(|editor| editor.clear());
        }

        // Pre-filled with a name nothing is using, so the shortest way
        // through is to press the button. herdr does the same, and the
        // reason is that a person who has not decided on a name yet still
        // wants the worktree.
        //
        // Both lists, because the branches are the half that decides:
        // `remove` never deletes a branch, so a name offered against the
        // worktrees alone comes back the moment its checkout goes and `add`
        // refuses it every time after that.
        let branch = crate::git::worktree::suggested_branch(
            self.tab_menu.worktrees(),
            &self.tab_menu.branches,
        );
        // Selected where the keyboard is in it, so that the first letter
        // typed replaces it; not where the keyboard is in the prompt, whose
        // first letter replaces it anyway, by way of the prompt.
        let select = self.tab_menu.field == CreatorField::Branch;
        if let Some(field) = self.worktree_branch() {
            field.edit(|editor| {
                editor.set_text(&branch);
                if select {
                    editor.select_all();
                }
            });
        }
        self.tab_menu.branch_offered = Some(branch);
        // Starting from the tab's own `HEAD`, every time the creator opens: a
        // pick left over from the last worktree would start this one somewhere
        // nobody chose for it.
        self.tab_menu.bases = super::tab_menu::bases(
            self.tab_menu.worktrees(),
            self.tab_menu.pane_directory.as_deref(),
            &self.tab_menu.branches,
            self.tab_menu.default_branch.as_deref(),
        );
        self.tab_menu.base = 0;
        self.tab_menu.base_scroll.lock().scroll_to_top();
        self.tab_menu.problem = None;
        self.tab_menu.mode = WorktreeMode::Creating;
        self.tab_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// What picking another agent changes besides the check and the
    /// keyboard, which the two ways of picking move differently: the name
    /// follows whichever prompt is now being asked for — none, for "Shell
    /// only".
    fn agent_picked(&mut self, ctx: &mut ViewContext<Self>) {
        self.follow_prompt();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Names the branch after the prompt, while the name is still one the
    /// creator put there.
    ///
    /// A name somebody typed is theirs and is left alone. The test is the
    /// field's own text against the last name offered, rather than a flag set
    /// by a keystroke, because the field has more ways in than keystrokes — a
    /// paste, a cut, an undo — and every one of them ends up as text.
    fn follow_prompt(&mut self) {
        let Some(branch) = self.worktree_branch().cloned() else {
            return;
        };
        let untouched = self.tab_menu.branch_offered.as_deref() == Some(branch.editor().text());
        if !untouched {
            return;
        }
        let prompt = match self.worktree_prompt() {
            Some(prompt) if self.tab_menu.asks_for_a_prompt() => prompt.editor().text().to_owned(),
            _ => String::new(),
        };
        let name = crate::git::worktree::branch_for_prompt(
            &prompt,
            self.tab_menu.worktrees(),
            &self.tab_menu.branches,
        );
        if branch.editor().text() != name {
            branch.edit(|editor| editor.set_text(&name));
        }
        self.tab_menu.branch_offered = Some(name);
    }

    /// Opens the menu on a tab, and reads the repository behind it.
    ///
    /// Pressing again on the tab whose menu is already up closes it, which is
    /// the options menu's rule and the one a person expects of anything that
    /// opens by being pressed. In practice the modal underlay gets that press first and
    /// dismisses on it; this is what makes the toggle right anyway, for the
    /// keyboard and for anything else that dispatches the action.
    fn open_tab_menu(&mut self, tab: TabId, ctx: &mut ViewContext<Self>) {
        if self.tab_menu.tab == Some(tab) {
            self.close_tab_menu(ctx);
            return;
        }

        let directory = self
            .tabs
            .get(tab)
            .and_then(|tab| tab.panes().focused())
            .and_then(|pane| pane.session().working_directory.clone());
        let Some(directory) = directory else {
            return;
        };
        self.open_tab_menu_at(tab, directory, ctx);
    }

    /// Opens the menu on a tab, about the repository `directory` is in, and
    /// reads it — never as a toggle.
    ///
    /// The directory is handed in because the questions about a task are
    /// about the pane whose row was pressed, which under `Panes` granularity
    /// need not be the one the tab has focused.
    fn open_tab_menu_at(&mut self, tab: TabId, directory: PathBuf, ctx: &mut ViewContext<Self>) {
        // A submenu is drawn inside the menu it hangs off, so opening this one
        // opens that one — on the row the tab speaks through, which is its
        // focused pane. Nothing happens to it when it is already there.
        let row = (self.tab_context_menu.tab != Some(tab))
            .then(|| self.tabs.get(tab).map(|tab| tab.panes().focused_id()))
            .flatten();
        // And nothing happens at all where the panel is not drawing that row,
        // for the reason `open_tab_context_menu` gives: the menu, and the list
        // inside it, would be state nothing paints, holding the keyboard from
        // every pane. This path used to go round that check, and a rename run
        // next found the invisible menu already up and was typed into it.
        // Every caller asks afterwards whether the list came up.
        if row.is_some_and(|row| !self.panel_draws_row(row, ctx)) {
            return;
        }

        // The menu on a block is never up at the same time. See
        // `a_popup_is_open`.
        self.close_block_menu(ctx);
        if let Some(row) = row {
            self.show_tab_context_menu(tab, row, ctx);
        }

        // The list takes the corner the explanation was hanging off.
        self.tab_context_menu.explaining = false;

        let epoch = self.tab_menu.next_epoch();
        self.tab_menu.opening = self.tab_menu.opening.wrapping_add(1);
        // The last opening's proof would be dropped on arrival.
        self.tab_menu.stop_landed_pass();
        self.tab_menu.tab = Some(tab);
        self.tab_menu.pane_directory = Some(directory.clone());
        self.tab_menu.mode = WorktreeMode::Listing;
        // Nothing picked out until an arrow key asks for a row. A menu that
        // opened with the first checkout lit would be one where Delete has a
        // target nobody aimed.
        self.tab_menu.selected = None;
        self.tab_menu.scroll.lock().scroll_to_top();
        self.tab_menu.sweep = Sweep::default();
        self.tab_menu.pruning = Pruning::default();
        self.tab_menu.finishing = Finishing::default();
        self.tab_menu.contents = Contents::Reading;
        self.tab_menu.branches.clear();
        self.tab_menu.default_branch = None;
        self.tab_menu.bases.clear();
        self.tab_menu.agents.clear();
        self.tab_menu.agent = 0;
        self.tab_menu.task = false;
        // Asked of the shell a new pane is about to run, which is the one the
        // line would be typed into; a window has one for all of its panes.
        self.tab_menu.prompt_holds =
            crate::plugins::wasm::quoting_holds_in(&self.terminals.as_ref(ctx).shell());
        self.tab_menu.landed = None;
        self.tab_menu.problem = None;
        self.tab_menu.working = false;
        self.tab_menu.store = self.worktrees_directory.clone();
        self.tab_menu.forget_hover_state();
        self.sync_input_keys();
        self.start_chomping(ctx);
        ctx.notify();

        let agent_directories = self.agent_directories.clone();
        let reading = ctx.background().spawn(async move {
            // With the repository's reads, on the pool: a look in every
            // directory of `PATH` is a few dozen `stat`s, which is nothing to
            // a worker and a stall on the frame on a slow disk.
            let agents = crate::agent::found_on(
                &agent_directories.unwrap_or_else(crate::agent::search_path),
            );
            let worktrees = crate::git::worktree::list(&directory)?;
            // Best effort, and second, because the two answers are not worth
            // the same. The listing *is* the menu, and failing to read it is a
            // message where the rows would be; the branches only feed the name
            // the creator offers, and a suggestion made without them is worse
            // than one made with them and far better than no menu at all.
            let branches = crate::git::worktree::branches(&directory).unwrap_or_default();
            // Here, with the rest, rather than when the creator opens: the
            // creator is a face of a menu that has already read everything it
            // shows, and it would otherwise open on a list still being read.
            let default = crate::git::worktree::default_branch(&directory, &branches);
            // Named, because the branches are read with their own error
            // swallowed and nothing else in the block says what this one is.
            Ok::<_, crate::git::worktree::Error>((worktrees, branches, default, agents))
        });

        ctx.spawn(reading, move |workspace, listed, ctx| {
            // The menu may have been taken down, or opened on another tab,
            // while git was being asked. The answer belongs to the question
            // it was asked for and to no other.
            if workspace.tab_menu.epoch != epoch {
                return;
            }
            workspace.tab_menu.contents = match listed {
                Ok((worktrees, branches, default, agents)) => {
                    workspace.tab_menu.repository = worktrees
                        .first()
                        .and_then(|worktree| worktree.path.file_name())
                        .map(|name| name.to_string_lossy().into_owned());
                    workspace.tab_menu.branches = branches;
                    workspace.tab_menu.default_branch = default;
                    workspace.tab_menu.agents = agents;
                    Contents::Ready(worktrees)
                }
                Err(problem) => Contents::Failed(problem.to_string()),
            };
            // Opened by "New task…", which asked for the creator and not for
            // the list the creator is made from.
            if std::mem::take(&mut workspace.tab_menu.task) {
                workspace.start_creating(true, ctx);
            }
            // For the list, which is what shows it. A question about a task
            // reads its own proof, of one branch rather than of all of them.
            if workspace.tab_menu.mode == WorktreeMode::Listing {
                workspace.read_landed(ctx);
            }
            ctx.notify();
        })
        .detach();
    }

    /// Asks which of the listed checkouts' work has landed on the base, and
    /// marks them when the answer comes.
    ///
    /// After the list rather than with it: the proof is a pass over the
    /// base's history, a second or two on a busy repository, and the list is
    /// what a person opened the menu to see. Nothing waits on it — the pirate
    /// does not chew, because nothing on screen is blocked — and the rows and
    /// the sweep that the answer adds simply appear.
    ///
    /// Kept for as long as the menu stays open, whatever it goes on to ask:
    /// the answer is about the repository, not about a question, so it is
    /// compared by the opening it was read for rather than by epoch. A removal
    /// reopens the menu, which reads it again.
    fn read_landed(&mut self, ctx: &mut ViewContext<Self>) {
        let (Contents::Ready(worktrees), Some(directory)) = (
            &self.tab_menu.contents,
            self.tab_menu.pane_directory.clone(),
        ) else {
            return;
        };
        let worktrees = worktrees.clone();
        let branches = self.tab_menu.branches.clone();
        let tab = self.tab_menu.tab;
        let opening = self.tab_menu.opening;
        let proofs = self.tab_menu.proofs.clone();
        let going = self.tab_menu.start_landed_pass();

        let reading = ctx.background().spawn(async move {
            super::tab_menu::landed_branches(&directory, &worktrees, &branches, &proofs, &going)
        });
        ctx.spawn(reading, move |workspace, landed, ctx| {
            // A pass that stopped was superseded, and has nothing to say.
            let Some(landed) = landed else {
                return;
            };
            if workspace.tab_menu.tab != tab || workspace.tab_menu.opening != opening {
                return;
            }
            workspace.tab_menu.landed = Some(landed);
            ctx.notify();
        })
        .detach();
    }

    /// Opens the active tab's context menu on its focused row, for a run that
    /// was asked to start with it up.
    ///
    /// No toggle and no git: the entries decide for themselves what they can
    /// say about the tab, and the one that has to ask git is the submenu's —
    /// see [`open_tab_menu_for_snapshot`](Self::open_tab_menu_for_snapshot),
    /// which is the flag that wants an answer in the frame it draws.
    pub fn open_tab_context_menu_for_snapshot(&mut self, ctx: &mut ViewContext<Self>) {
        let tab = self.tabs.active_id();
        let Some(row) = self.tabs.get(tab).map(|tab| tab.panes().focused_id()) else {
            return;
        };
        self.show_tab_context_menu(tab, row, ctx);
    }

    /// Opens the menu on the active tab and reads the repository *now*, for a
    /// run that was asked to start with it up.
    ///
    /// Blocking, and only here: a snapshot draws one frame and would otherwise
    /// photograph the menu saying it is still reading. Every other way in goes
    /// through [`Self::open_tab_menu`] and its background read.
    pub fn open_tab_menu_for_snapshot(&mut self, ctx: &mut ViewContext<Self>) {
        let tab = self.tabs.active_id();

        // The demo's directories are invented — they name a checkout of Crook
        // that is not on this machine — and a menu about a repository that
        // does not exist is a picture of an error message. The focused pane is
        // pointed at the directory the process is actually running in, which
        // is a repository whenever anybody is looking at this flag.
        if let Some(directory) = std::env::current_dir().ok().filter(|path| path.is_dir())
            && let Some(pane) = self.tabs.focused_pane_id()
        {
            self.update_session(pane, ctx, |session| {
                session.working_directory = Some(directory);
            });
        }

        self.open_tab_menu(tab, ctx);
        if !self.tab_menu.is_open() {
            return;
        }

        let Some(directory) = self.tab_menu.pane_directory.clone() else {
            return;
        };
        self.tab_menu.contents = match crate::git::worktree::list(&directory) {
            Ok(worktrees) => {
                self.tab_menu.repository = worktrees
                    .first()
                    .and_then(|worktree| worktree.path.file_name())
                    .map(|name| name.to_string_lossy().into_owned());
                self.tab_menu.branches =
                    crate::git::worktree::branches(&directory).unwrap_or_default();
                self.tab_menu.default_branch =
                    crate::git::worktree::default_branch(&directory, &self.tab_menu.branches);
                self.tab_menu.agents = crate::agent::found_on(
                    &self
                        .agent_directories
                        .clone()
                        .unwrap_or_else(crate::agent::search_path),
                );
                self.tab_menu.landed = super::tab_menu::landed_branches(
                    &directory,
                    &worktrees,
                    &self.tab_menu.branches,
                    &self.tab_menu.proofs,
                    &|| true,
                );
                Contents::Ready(worktrees)
            }
            Err(problem) => Contents::Failed(problem.to_string()),
        };
        ctx.notify();
    }

    /// Puts the menu into its creator, for a run that was asked to start there.
    pub fn start_creating_worktree(&mut self, ctx: &mut ViewContext<Self>) {
        self.apply_worktree(WorktreeAction::StartCreating, ctx);
    }

    /// Has the creator say `branch` is the name it was given, a branch nobody
    /// has checked out, and offer to check it out: what a Create on that name
    /// ends on, and `--branch-exists`.
    pub fn say_the_branch_exists(&mut self, branch: &str, ctx: &mut ViewContext<Self>) {
        if let Some(field) = self.worktree_branch() {
            field.edit(|editor| editor.set_text(branch));
        }
        let problem = crate::git::worktree::Error::BranchExists {
            branch: branch.to_owned(),
        };
        self.tab_menu.say_branch_exists(
            format!("{problem}, and nothing has it checked out."),
            branch.to_owned(),
        );
        ctx.notify();
    }

    /// Puts it into its creator as "New task…" opens it, for a run that was
    /// asked to start there.
    pub fn start_new_task(&mut self, ctx: &mut ViewContext<Self>) {
        self.start_creating(true, ctx);
    }

    /// Puts it into its sweep, for a run that was asked to start there.
    ///
    /// Blocking, and only here, for the reason
    /// [`open_tab_menu_for_snapshot`](Self::open_tab_menu_for_snapshot) is: a
    /// snapshot draws one frame, and the frame this face is worth
    /// photographing in is the one after every checkout has been looked in.
    pub fn start_tidying_worktrees(&mut self, ctx: &mut ViewContext<Self>) {
        let free = super::tab_menu::free_checkouts(self);
        if free.is_empty() {
            return;
        }

        let mut going = Vec::new();
        let mut kept = Vec::new();
        let mut submodules = Vec::new();
        for (path, label) in free {
            match crate::git::worktree::local_work(&path) {
                Ok(local) if !local.blocks_removal() => going.push(Going { path, label, local }),
                Ok(local) if !local.holds_work() => {
                    submodules.push(label.clone());
                    kept.push(label);
                }
                _ => kept.push(label),
            }
        }

        self.tab_menu.next_epoch();
        self.tab_menu.mode = WorktreeMode::Tidying;
        self.tab_menu.sweep = Sweep::Ready {
            going,
            kept,
            submodules,
        };
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        ctx.notify();
    }

    /// Puts it into its sweep part way through, for a run that was asked to
    /// start there.
    ///
    /// Staged, and only here: the face is on screen for exactly as long as
    /// git takes and a snapshot cannot catch it, so the numbers are invented
    /// — six going, two gone, the third under the knife, mouth wide — and
    /// nothing is deleted for a picture. The branch named is a real one when
    /// the repository has a free checkout, so that the line reads as it would.
    pub fn stage_sweeping_worktrees(&mut self, ctx: &mut ViewContext<Self>) {
        let current = super::tab_menu::free_checkouts(self)
            .into_iter()
            .next()
            .map(|(_, label)| label)
            .unwrap_or_else(|| "worktree/amber-anchor-0155".to_owned());

        self.tab_menu.next_epoch();
        self.tab_menu.mode = WorktreeMode::Tidying;
        self.tab_menu.sweep = Sweep::Removing {
            done: 2,
            of: 6,
            current: Some(current),
            stopping: false,
        };
        self.tab_menu.chomp = 2;
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        ctx.notify();
    }

    /// Takes the menu down.
    fn close_tab_menu(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.tab_menu.is_open() {
            return;
        }

        self.tab_menu.next_epoch();
        self.tab_menu.stop_landed_pass();
        self.tab_menu.tab = None;
        self.tab_menu.mode = WorktreeMode::Listing;
        self.tab_menu.selected = None;
        self.tab_menu.sweep = Sweep::default();
        self.tab_menu.pruning = Pruning::default();
        self.tab_menu.finishing = Finishing::default();
        self.tab_menu.contents = Contents::Reading;
        self.tab_menu.branches.clear();
        self.tab_menu.default_branch = None;
        self.tab_menu.bases.clear();
        self.tab_menu.agents.clear();
        self.tab_menu.agent = 0;
        self.tab_menu.task = false;
        self.tab_menu.landed = None;
        self.tab_menu.problem = None;
        self.tab_menu.working = false;
        self.tab_menu.chomp = 0;
        self.tab_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// How far into its breath a running agent's mark is, in frames.
    ///
    /// Frame zero, the full colour, while the window keeps still — whatever
    /// the count says, so that a mark is still from the very frame the
    /// setting changed rather than from the chain's next tick.
    pub fn breath(&self) -> usize {
        if self.motion_is_reduced() {
            return 0;
        }
        self.breath
    }

    /// Puts the breath at `frame`, for a test that wants a frame the chain
    /// it does not start would have drawn.
    #[cfg(test)]
    pub(super) fn set_breath(&mut self, frame: usize) {
        self.breath = frame;
    }

    /// Lets a running agent's mark breathe from now on, and starts it if an
    /// agent is already at work. Call once, after the window exists.
    pub fn let_marks_breathe(&mut self, ctx: &mut ViewContext<Self>) {
        self.marks_breathe = true;
        self.start_breathing(ctx);
    }

    /// Starts the running marks breathing, unless they already are or there
    /// is no breath to draw.
    ///
    /// Called whenever a pane turns to running, the window comes back into
    /// sight, or motion is allowed again. The chain runs for as long as
    /// [`Self::breath_goes_on`] says and then ends, the way the pirate's bite
    /// ends with the wait it was drawn for — so a window whose agents have
    /// all stopped, or never started, has no tick at all.
    fn start_breathing(&mut self, ctx: &mut ViewContext<Self>) {
        if self.breathing || !self.breath_goes_on() {
            return;
        }
        self.breathing = true;
        self.keep_breathing(ctx);
    }

    /// Whether there is a breath to move: the window on a desktop let the
    /// marks breathe, an agent is running, and the window can be seen and
    /// has not been asked to keep still.
    fn breath_goes_on(&self) -> bool {
        self.marks_breathe
            && !self.window_occluded
            && !self.motion_is_reduced()
            && self.an_agent_is_running()
    }

    /// Waits out one frame of the breath and draws the next, while there is
    /// a breath to move.
    ///
    /// The bite's shape and the bite's argument for not being counted in
    /// `PARKED_WORKERS`: one chain at most, parking a worker for one
    /// [`BREATH_FRAME`](crate::plugins::tabs::BREATH_FRAME) at a time. It
    /// repaints only while a running mark is where the panel shows it — see
    /// [`Self::breath_shows`] — and keeps counting either way, which costs
    /// nothing and means the list it comes back to is mid-breath rather than
    /// restarting it.
    fn keep_breathing(&self, ctx: &mut ViewContext<Self>) {
        let waiting = ctx
            .background()
            .spawn(async { std::thread::sleep(crate::plugins::tabs::BREATH_FRAME) });

        ctx.spawn(waiting, |workspace, (), ctx| {
            if workspace.breath_goes_on() {
                workspace.breath = workspace.breath.wrapping_add(1);
                if workspace.breath_shows() {
                    ctx.notify();
                }
                workspace.keep_breathing(ctx);
                return;
            }
            // Over: no agent runs, or nobody can see the window, or it was
            // asked to keep still. Back to the full colour for whatever
            // breath starts next, and no repaint: no mark is drawn running
            // any more, or none moving, or none anybody would see.
            workspace.breathing = false;
            workspace.breath = 0;
        })
        .detach();
    }

    /// Whether the next frame of the breath is worth drawing: a running
    /// mark is where a person could see it move.
    ///
    /// In a window in sight, with the tab list the thing in the sidebar — a
    /// hidden panel or a settings page has no mark on it to move — and with
    /// a running mark inside the list's viewport. Scrolled out of it, the
    /// frame would draw the same panel again, and a frame is the whole
    /// window: the cost grows with every tab in it, for a mark nobody sees.
    pub(super) fn breath_shows(&self) -> bool {
        !self.window_occluded && self.panel_search_is_showing() && self.a_running_mark_shows()
    }

    /// Whether a running mark was drawn inside the list's viewport on the
    /// last frame: on a row whose agent is running, or on a group's heading
    /// that carries the mark for the worst of its members — the one place a
    /// folded group's running member has a mark at all.
    ///
    /// Asked of where the last frame put the rows, which is right for the
    /// same reason it is for a scroll to a row: rows do not move without a
    /// frame, and a scroll is one.
    fn a_running_mark_shows(&self) -> bool {
        let (offset, viewport) = {
            let scroll = self.panel_scroll.lock();
            (scroll.offset(), scroll.viewport())
        };
        let rows = &self.panel_rows;
        let shows = |row: tabs_panel::geometry::RowBox| row.shows_in(offset, viewport);

        self.tabs.panes().any(|(_, pane)| {
            pane.status() == AgentStatus::Running && rows.get(pane.id()).is_some_and(shows)
        }) || rows.headings().into_iter().any(|(group, heading)| {
            shows(heading)
                && crate::plugins::tabs::group_rollup(self, group)
                    .is_some_and(|rollup| rollup.status == AgentStatus::Running)
        })
    }

    /// Whether the chain that moves the breath is running.
    #[cfg(test)]
    pub(super) fn is_breathing(&self) -> bool {
        self.breathing
    }

    /// Whether the chain that blinks the caret is running.
    #[cfg(test)]
    pub(super) fn is_blinking(&self) -> bool {
        self.blinking
    }

    /// Whether any pane in the window shows a running agent.
    fn an_agent_is_running(&self) -> bool {
        self.tabs
            .panes()
            .any(|(_, pane)| pane.status() == AgentStatus::Running)
    }

    /// Starts the pirate chewing, unless he already is or there is nothing
    /// to chew on.
    ///
    /// Called by everything that puts the menu into a wait. The chain it
    /// starts runs for as long as [`TabMenuState::is_busy`] says so and then
    /// ends, so there is one chain at most and none at all while the menu is
    /// showing a list nobody is waiting on — which is how the window's rule
    /// against idle ticks survives an animation.
    fn start_chomping(&mut self, ctx: &mut ViewContext<Self>) {
        if self.tab_menu.chomping || !self.tab_menu.is_busy() {
            return;
        }
        self.tab_menu.chomping = true;
        self.keep_chomping(ctx);
    }

    /// Waits out one frame of the bite and draws the next, while there is
    /// something to wait on.
    ///
    /// A chain rather than a timer, like the caret's blink — the next frame is
    /// asked for by the previous one landing, so there is exactly one wait
    /// outstanding and nothing to cancel. Unlike the blink it is not counted
    /// in `PARKED_WORKERS`: it parks a worker for a frame at a time and only
    /// while a git command is running for this menu, which is a wait bounded
    /// by a tenth of a second rather than by how long a window stays open.
    fn keep_chomping(&self, ctx: &mut ViewContext<Self>) {
        let waiting = ctx
            .background()
            .spawn(async { std::thread::sleep(crate::pirate::FRAME) });

        ctx.spawn(waiting, |workspace, (), ctx| {
            if workspace.tab_menu.is_busy() {
                workspace.tab_menu.chomp += 1;
                ctx.notify();
                workspace.keep_chomping(ctx);
                return;
            }
            // Over, and back to a whole face for whatever wait comes next.
            // The frame is not drawn anywhere once nothing is busy, so this
            // is bookkeeping rather than a repaint.
            workspace.tab_menu.chomping = false;
            workspace.tab_menu.chomp = 0;
        })
        .detach();
    }

    /// Everything the menu on a block does.
    ///
    /// Every entry closes the menu on its way out, which is the opposite of
    /// the tab options menu's rule and for the opposite reason: that one is a
    /// panel of preferences somebody changes three of at a time, and this is a
    /// list of things to *do*, each of which is done once. A menu still up
    /// after its entry ran would be a menu waiting to be told a second time.
    fn apply_block(&mut self, action: BlockAction, ctx: &mut ViewContext<Self>) {
        match action {
            BlockAction::OpenMenu { pane, block } => self.open_block_menu(pane, block, ctx),
            BlockAction::CloseMenu => self.close_block_menu(ctx),
            BlockAction::Copy(part) => {
                self.copy_block_part(part, ctx);
                self.close_block_menu(ctx);
            }
            BlockAction::ScrollTo(edge) => {
                self.scroll_to_block_edge(edge, ctx);
                self.close_block_menu(ctx);
            }
            BlockAction::Rerun => {
                self.rerun_block_command(ctx);
                self.close_block_menu(ctx);
            }
            BlockAction::ToggleBookmark => {
                if let Some((pane, block)) = self.block_target()
                    && let Some(view) = self.pane_blocks(pane)
                {
                    view.toggle_bookmark(block);
                    ctx.notify();
                }
                self.close_block_menu(ctx);
            }
            BlockAction::FilterOutput => {
                let target = self.block_target();
                self.close_block_menu(ctx);
                // Only a block that said where its output starts, which is the
                // rule the menu's row is disabled by: a filter keeps the
                // command and the output lines that match, and with no line
                // between the two there is nothing to keep the command by.
                // The row never sends this for such a block; `filter-block`
                // reaches here without asking the row.
                if let Some((pane, block)) = target
                    && self
                        .block_facts(pane, block, ctx)
                        .is_some_and(|facts| facts.output_from.is_some())
                    && let Some(find) = self.find(pane).cloned()
                {
                    find.set_filter(Some(block));
                    self.apply_find(pane, FindAction::Open, ctx);
                }
            }
            BlockAction::JumpToBookmark { pane, older } => {
                self.jump_to_bookmark(pane, older, ctx);
            }
            BlockAction::RevealTop { pane, block } => self.reveal_block_top(pane, block, ctx),
            BlockAction::SelectUp(pane) => self.step_block_selection(pane, false, ctx),
            BlockAction::SelectDown(pane) => self.step_block_selection(pane, true, ctx),
            BlockAction::ClearSelection(pane) => {
                if self.clear_block_selection(pane) {
                    ctx.notify();
                }
            }
            BlockAction::CopySelection(pane) => self.copy_selected_block(pane, ctx),
            BlockAction::Page { pane, down } => self.page_output(pane, down, ctx),
            BlockAction::ScrollToEnd { pane, bottom } => {
                self.scroll_output_to_end(pane, bottom, ctx);
            }
            BlockAction::Clear(pane) => self.clear_blocks(pane, ctx),
        }
    }

    /// Clears a pane: its finished commands and its scrollback go, and the
    /// block that is open stays — the prompt, or a command still running.
    ///
    /// What the pane kept about its blocks goes with them, since each piece
    /// of it names a block that is gone or a place in a list that is: where
    /// the list was scrolled to, the keyboard's selection and a dragged one,
    /// the bookmarks, a menu up on one of them, and the find bar with its
    /// filter — closed the way Escape closes it, the query kept for next
    /// time. Nothing asks first and nothing undoes it, as in every terminal
    /// that has a clear.
    fn clear_blocks(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some((handle, _)) = self.terminal(pane, ctx) else {
            return;
        };
        let dropped = handle.clear_blocks();
        // Only when a command was among them: a second clear, with nothing
        // run since the first, lets go of nothing that ran, and the command
        // the first one let go of is still the newest to have finished.
        if let Some(last) = dropped
            .iter()
            .rev()
            .find(|block| crate::control::blocks::is_command(block))
        {
            self.cleared_exits.insert(pane, last.exit);
        }
        if let Some(interaction) = self.interactions.get(&pane) {
            interaction.blocks.clear();
            interaction.selection.clear();
        }
        if self.block_menu.on.is_some_and(|(on, _)| on == pane) {
            self.close_block_menu(ctx);
        }
        if self.find(pane).is_some_and(PaneFind::is_open) {
            self.apply_find(pane, FindAction::Close, ctx);
        }
        ctx.notify();
    }

    /// Whether a pane is drawing its output as a list of blocks.
    ///
    /// The other answer is one grid a full-screen program owns, and the two
    /// scroll different things: the list has its own offset, and the grid has
    /// the emulator's history behind it.
    fn draws_blocks(&self, pane: PaneId, app: &AppContext) -> bool {
        self.terminal(pane, app).is_some_and(|(_, snapshot)| {
            pane_surface::of(&snapshot, Instant::now()).surface == Surface::Blocks
        })
    }

    /// Scrolls a pane's output by a screenful.
    ///
    /// One gesture over the two surfaces, which is the split the wheel already
    /// makes: a list of blocks moves its own offset, and a grid moves the
    /// emulator's history. Nothing is sent to the program either way — the
    /// chord carries a Shift, and a Shift over this pane has always meant
    /// "Crook's own scrollback" rather than whatever is running.
    fn page_output(&mut self, pane: PaneId, down: bool, ctx: &mut ViewContext<Self>) {
        if self.draws_blocks(pane, ctx) {
            if let Some(view) = self.pane_blocks(pane)
                && view.apply(ScrollCause::Page { down })
            {
                ctx.notify();
            }
            return;
        }

        let Some((handle, snapshot)) = self.terminal(pane, ctx) else {
            return;
        };
        // Positive is back into history, which is the sense the emulator and
        // the wheel both use and the opposite of the list's.
        let step = (snapshot.rows as f32 - PAGE_OVERLAP).max(1.) as i32;
        handle.scroll_lines(if down { -step } else { step });
        ctx.notify();
    }

    /// Takes a pane's output to the oldest thing it holds, or back to the
    /// newest.
    fn scroll_output_to_end(&mut self, pane: PaneId, bottom: bool, ctx: &mut ViewContext<Self>) {
        if self.draws_blocks(pane, ctx) {
            if let Some(view) = self.pane_blocks(pane)
                && view.apply(ScrollCause::ToEnd { bottom })
            {
                ctx.notify();
            }
            return;
        }

        let Some((handle, _)) = self.terminal(pane, ctx) else {
            return;
        };
        if bottom {
            handle.scroll_to_bottom();
        } else {
            handle.scroll_to_top();
        }
        ctx.notify();
    }

    /// Steps a pane's block selection: `down` towards the prompt, otherwise
    /// towards the older commands at the top.
    ///
    /// The one gesture for both directions, because they are one line of
    /// reasoning about the same three positions — at the prompt, on a block,
    /// on the oldest block — and splitting it would be two arms that had to
    /// agree about the middle. Stepping down off the last block goes back to
    /// the prompt, which is what a person on the newest command means by
    /// "further down"; stepping up from the prompt lands on the last block.
    fn step_block_selection(&mut self, pane: PaneId, down: bool, ctx: &mut ViewContext<Self>) {
        let Some(history) = self.terminal_blocks(pane, ctx) else {
            return;
        };
        let count = history.len();
        if count == 0 {
            return;
        }
        let Some(view) = self.pane_blocks(pane) else {
            return;
        };
        let current = view
            .selected()
            .and_then(|id| history.iter().position(|block| block.id == id));

        // `None` means "leave it": at the oldest block Up does nothing, and at
        // the prompt Down does nothing. The inner value is where to land, with
        // `None` standing for the prompt.
        let target: Option<Option<usize>> = if down {
            match current {
                None => None,
                Some(index) if index + 1 < count => Some(Some(index + 1)),
                Some(_) => Some(None),
            }
        } else {
            match current {
                None => Some(Some(count - 1)),
                Some(index) if index > 0 => Some(Some(index - 1)),
                Some(_) => None,
            }
        };
        let Some(landing) = target else {
            return;
        };

        let block = landing.and_then(|index| history.get(index).map(|block| block.id));
        if !view.select(block) {
            return;
        }
        // A block selection and a dragged text selection are two answers to
        // "what would a copy take", so only one may be live at a time.
        if let Some(interaction) = self.interactions.get(&pane) {
            interaction.selection.clear();
        }
        if let Some(index) = landing {
            self.scroll_block_into_view(pane, index);
        }
        ctx.notify();
    }

    /// Selects the nearest bookmarked block past the selected one, older or
    /// newer, and brings it into view.
    ///
    /// From the prompt, older is the newest bookmark — the one a person is
    /// most likely reaching back for — and newer is nothing. Past the last
    /// bookmark in either direction nothing moves: a jump that wrapped round
    /// would land somewhere a person has to look for.
    fn jump_to_bookmark(&mut self, pane: PaneId, older: bool, ctx: &mut ViewContext<Self>) {
        let (Some(history), Some(view)) = (self.terminal_blocks(pane, ctx), self.pane_blocks(pane))
        else {
            return;
        };
        let current = view
            .selected()
            .and_then(|id| history.iter().position(|block| block.id == id));
        let marked = |index: &usize| {
            history
                .get(*index)
                .is_some_and(|block| view.is_bookmarked(block.id))
        };
        let landing = if older {
            (0..current.unwrap_or(history.len())).rev().find(marked)
        } else {
            current.and_then(|current| (current + 1..history.len()).find(marked))
        };
        let Some(index) = landing else {
            return;
        };
        if !view.select(history.get(index).map(|block| block.id)) {
            return;
        }
        if let Some(interaction) = self.interactions.get(&pane) {
            interaction.selection.clear();
        }
        self.scroll_block_into_view(pane, index);
        ctx.notify();
    }

    /// Lets go of a pane's block selection, reporting whether there was one.
    fn clear_block_selection(&mut self, pane: PaneId) -> bool {
        self.pane_blocks(pane).is_some_and(|view| view.select(None))
    }

    /// Puts the selected block's whole text on the clipboard — the rows it
    /// shows, when it is the block the find bar is filtering, as its copy
    /// square takes.
    fn copy_selected_block(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(block) = self.pane_blocks(pane).and_then(PaneBlocks::selected) else {
            return;
        };
        if let Some(text) = self.shown_rows_text(pane, block, 0, ctx) {
            self.clipboard.write(text.trim_end());
        }
    }

    /// Brings the block at `index` into the pane's viewport if it is not
    /// already, the way stepping the find bar's matches does.
    fn scroll_block_into_view(&self, pane: PaneId, index: usize) {
        let Some(view) = self.pane_blocks(pane) else {
            return;
        };
        let line = view.with_heights(|heights| heights.start(index));
        let offset = view.offset();
        let viewport = view.viewport();
        if line >= offset && line < offset + viewport {
            return;
        }
        let target = (line - viewport / 3.).max(0.);
        view.apply(ScrollCause::ToLine(target));
    }

    /// Opens the menu on one block, and reads what it needs off it.
    ///
    /// Pressing the dots of the block whose menu is already up closes it,
    /// which is what every other popup in the window does.
    fn open_block_menu(&mut self, pane: PaneId, block: BlockId, ctx: &mut ViewContext<Self>) {
        if self.block_menu.on == Some((pane, block)) {
            self.close_block_menu(ctx);
            return;
        }
        if !self.block_menu_is_available() {
            // Nothing to show. The dots are not drawn either, so this is the
            // keyboard's and the command line's way in rather than the
            // pointer's.
            return;
        }

        let Some(history) = self.terminal_blocks(pane, ctx) else {
            return;
        };
        let Some(found) = history.iter().find(|finished| finished.id == block) else {
            // The block was evicted between the press and this action, which
            // takes a session ten thousand commands long. There is nothing to
            // open a menu about.
            return;
        };
        let directory = found.working_directory.clone();
        let elsewhere = !crate::tab::on_this_machine(found.working_host.as_deref());
        let command = found.command.clone();
        let exit = found.exit;
        let output_from = found.output_from;

        // Two popups are never up at once. See `a_popup_is_open`.
        self.close_menu();
        self.close_tab_menu(ctx);

        // The branch of the directory the *block* ran in, not of the pane's
        // session: a person reading a command from an hour ago is asking what
        // it was run against, and the pane may have been `cd`ed twice since.
        // Cheap enough to do here — it walks up for `.git` and reads one small
        // file, and spawns nothing — which is why it is not a background task
        // whose answer would arrive after the menu was drawn.
        //
        // None for a block that ran on another machine: the path is a
        // directory there, and this machine's checkout at the same path is
        // not the one the command ran against.
        self.block_menu.branch = directory
            .as_deref()
            .filter(|_| !elsewhere)
            .and_then(crate::git::current_branch)
            .map(|head| head.label().to_owned());
        self.block_menu.on = Some((pane, block));
        self.block_menu.bookmarked = self
            .pane_blocks(pane)
            .is_some_and(|view| view.is_bookmarked(block));
        // Read once, like the bookmark: the menu is a popup, and the bar
        // cannot be typed into under one, so what the filter shows holds
        // still for as long as the rows saying so are up.
        self.block_menu.filtered = self
            .filtered_rows(pane, ctx)
            .is_some_and(|(filtered, ..)| filtered == block);
        // The corner the popup hangs off is written by the *paint* of the
        // frame that draws the block's controls, so a menu opened from the
        // keyboard on a block the pointer has never been over has no corner
        // yet — and whatever the last hover left would put this menu on
        // somebody else's block. Cleared, so the first frame uses `anchor`'s
        // own fallback — the pane's top-right, where a block's controls are —
        // and the paint at the end of it puts the real corner in for the next
        // one. `PaintContext` cannot ask for that next frame, which is why
        // this is a fallback rather than a fix.
        if let Some(view) = self.pane_blocks(pane)
            && view.hovered() != Some(block)
        {
            view.set_menu_at(None);
        }
        self.block_menu.directory = directory;
        self.block_menu.elsewhere = elsewhere;
        self.block_menu.command = command;
        self.block_menu.exit = exit;
        self.block_menu.output_from = output_from;
        self.block_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Takes the block menu down.
    fn close_block_menu(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.block_menu.is_open() {
            return;
        }

        self.block_menu.on = None;
        self.block_menu.branch = None;
        self.block_menu.directory = None;
        self.block_menu.elsewhere = false;
        self.block_menu.command = None;
        self.block_menu.exit = None;
        self.block_menu.output_from = None;
        self.block_menu.forget_hover_state();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Which block a block command acts on.
    ///
    /// The menu's, while one is up, and otherwise the one the keyboard has
    /// selected in the focused pane. That fallback is what makes every entry
    /// of the block menu a chord as well as a row — the arrangement
    /// [`Self::menu_target`] already gives a tab's menu — and it is the whole
    /// of why those entries are not pointer-only.
    fn block_target(&self) -> Option<(PaneId, BlockId)> {
        if let Some(on) = self.block_menu.on {
            return Some(on);
        }
        let pane = self.tabs.focused_pane_id()?;
        Some((pane, self.pane_blocks(pane)?.selected()?))
    }

    /// The three facts about a block that are not its rows.
    ///
    /// `None` for a block the history no longer holds, which is a block
    /// evicted between the keystroke and the action.
    fn block_facts(&self, pane: PaneId, block: BlockId, app: &AppContext) -> Option<BlockFacts> {
        let history = self.terminal_blocks(pane, app)?;
        let found = history.iter().find(|finished| finished.id == block)?;
        Some(BlockFacts {
            command: found.command.clone(),
            directory: found.working_directory.clone(),
            elsewhere: !crate::tab::on_this_machine(found.working_host.as_deref()),
            output_from: found.output_from,
        })
    }

    /// Puts one of the block's facts on the clipboard.
    ///
    /// The two that are text out of the terminal go through the same region a
    /// drag over the block makes — see
    /// [`block_text`] — so that the menu, the
    /// copy control beside it and a selection cannot disagree about where a
    /// folded line ends. The three that are facts *about* the block are copied
    /// as they were read when the menu opened.
    fn copy_block_part(&mut self, part: BlockPart, ctx: &mut ViewContext<Self>) {
        let Some((pane, block)) = self.block_target() else {
            return;
        };

        // Read off the block itself rather than off the menu's cache. The
        // cache exists because the menu is *drawn* from it — a row that says
        // "Copy the branch" has to know there is one before it is pressed —
        // not because these are expensive to find, and a chord pressed with no
        // menu up has to copy exactly what the row would have.
        let facts = self.block_facts(pane, block, ctx);

        let text = match part {
            BlockPart::Whole => self.shown_rows_text(pane, block, 0, ctx),
            // Nothing at all for a block whose shell never said where its
            // output starts — the row that would ask for it is drawn as one
            // that cannot be pressed, and this is the same answer from the
            // other side.
            BlockPart::Output => facts
                .as_ref()
                .and_then(|facts| facts.output_from)
                .and_then(|from| self.shown_rows_text(pane, block, from, ctx)),
            BlockPart::Command => facts.and_then(|facts| facts.command),
            BlockPart::Directory => facts
                .and_then(|facts| facts.directory)
                .map(|directory| directory.to_string_lossy().into_owned()),
            // The branch of the directory the *block* ran in. Taken from the
            // menu while one is up, because it read it when it opened and a
            // second walk could answer differently; worked out here otherwise,
            // which is the same walk `open_block_menu` does — and, as there,
            // none for a block that ran on another machine.
            BlockPart::Branch => match self.block_menu.on {
                Some(_) => self.block_menu.branch.clone(),
                None => facts
                    .filter(|facts| !facts.elsewhere)
                    .and_then(|facts| facts.directory)
                    .as_deref()
                    .and_then(crate::git::current_branch)
                    .map(|head| head.label().to_owned()),
            },
        };
        let Some(text) = text else {
            return;
        };
        // Trimmed at the end for the reason the copy control trims: a block's
        // last rows are blank as often as not, and a paste that ends in three
        // newlines runs whatever was in the field.
        self.clipboard.write(text.trim_end());
        ctx.notify();
    }

    /// One block's rows from `from` onwards, as a copy of them would read.
    ///
    /// Every row, whether or not the find bar is filtering the block: this is
    /// what the block printed, for the readers that are not looking at it —
    /// a plugin's menu entry, `crook pane`, the run report. A copy a person
    /// makes is [`Self::shown_rows_text`].
    pub(crate) fn block_rows_text(
        &self,
        pane: PaneId,
        block: BlockId,
        from: usize,
        app: &AppContext,
    ) -> Option<String> {
        let (_, snapshot) = self.terminal(pane, app)?;
        let history = self.terminal_blocks(pane, app)?;
        block_text(&Blocks::list(&history, &snapshot), block, from, None)
    }

    /// One block's rows from `from` onwards as a copy a person makes of it
    /// reads: only the rows the find bar's filter is showing, when it is
    /// filtering this block.
    ///
    /// The copy square on the block takes the same, through the filter the
    /// list was drawn with — see
    /// [`BlockList::with_filter`](super::BlockList::with_filter).
    fn shown_rows_text(
        &self,
        pane: PaneId,
        block: BlockId,
        from: usize,
        app: &AppContext,
    ) -> Option<String> {
        let (_, snapshot) = self.terminal(pane, app)?;
        let history = self.terminal_blocks(pane, app)?;
        let filtered = self.filtered_rows(pane, app);
        let filter = as_filter(filtered.as_ref());
        block_text(&Blocks::list(&history, &snapshot), block, from, filter)
    }

    /// Whether a pane's shell has gone: it has exited, or it never opened
    /// and is not on its way.
    ///
    /// For the command line's `--run`, which has nothing left to type into
    /// once this is true.
    pub fn shell_is_gone(&self, pane: PaneId, app: &AppContext) -> bool {
        let terminals = self.terminals.as_ref(app);
        !terminals.is_opening(pane)
            && terminals
                .handle(pane)
                .is_none_or(|handle| handle.has_exited())
    }

    /// Every finished block of a pane as a report: the command line, then
    /// what it printed, block after block — or `None` when no command has
    /// finished, which is what a shell without marks looks like all session.
    ///
    /// For the windowed `--run`, which types its commands one after another
    /// and says at the end what came of them; the snapshot's `--run` reports
    /// each as it settles, and this is the same report in one piece.
    pub fn blocks_report(&self, pane: PaneId, app: &AppContext) -> Option<String> {
        let history = self.terminal_blocks(pane, app)?;
        if history.is_empty() {
            return None;
        }
        let mut report = String::new();
        for block in history.iter() {
            let command = block
                .command
                .as_deref()
                .unwrap_or("(a command the shell did not echo)");
            report.push_str(&format!("$ {command}\n"));
            let output = self
                .block_rows_text(pane, block.id, block.output_from.unwrap_or(0), app)
                .unwrap_or_default();
            let output = output.trim_end();
            if !output.is_empty() {
                report.push_str(output);
                report.push('\n');
            }
            // The status when the shell reported one and it was not zero: the
            // point of the report is evidence that the run worked, and a
            // command that failed with nothing to say — `false`, a `test`, a
            // build that printed only to a file — is otherwise a blank a
            // reader would read as success. A zero is the expected case and
            // said with silence, so the line marks the exception and only it.
            if let Some(code) = block.exit.filter(|code| *code != 0) {
                report.push_str(&format!("[exit {code}]\n"));
            }
        }
        Some(report)
    }

    /// The newest finished block, or `None` before any command has finished.
    ///
    /// For the command line's `--run`, which types a command and wants to
    /// know when a block has closed behind it: the id moves, whatever the
    /// count does once the front of the list is being evicted.
    pub fn newest_block(&self, pane: PaneId, app: &AppContext) -> Option<BlockId> {
        Some(self.terminal_blocks(pane, app)?.iter().last()?.id)
    }

    /// What the newest finished block printed, as a copy of it would read.
    ///
    /// The other half of `--run`'s report. The grid is the wrong thing to
    /// print for a shell with marks: a finished command's rows leave it for
    /// the block, and what is left is the prompt over the blank lines above
    /// it. From where the shell said the output began, or the whole block
    /// when it never said — the report is for a person, and the echoed
    /// command line is a better thing to include than nothing.
    pub fn newest_block_output(&self, pane: PaneId, app: &AppContext) -> Option<String> {
        let history = self.terminal_blocks(pane, app)?;
        let block = history.iter().last()?;
        let from = block.output_from.unwrap_or(0);
        let text = self.block_rows_text(pane, block.id, from, app)?;
        Some(text.trim_end().to_owned())
    }

    /// Brings one edge of the block the menu is up on to the matching edge of
    /// the pane.
    ///
    /// The arithmetic is the list's own prefix sum, which is where the height
    /// of every block above this one is already kept — measuring it a second
    /// way would be a second answer to "how tall is a block", and the pane
    /// would jump to a row nobody asked for.
    fn scroll_to_block_edge(&mut self, edge: BlockEdge, ctx: &mut ViewContext<Self>) {
        let Some((pane, block)) = self.block_target() else {
            return;
        };
        let (Some(view), Some(history)) = (self.pane_blocks(pane), self.terminal_blocks(pane, ctx))
        else {
            return;
        };
        let Some(index) = history.iter().position(|finished| finished.id == block) else {
            return;
        };

        let viewport = view.viewport();
        let line = view.with_heights(|heights| match edge {
            BlockEdge::Top => heights.start(index),
            // The block's own last line at the bottom of the box. A block
            // taller than the pane therefore ends up with its *end* on screen,
            // which is what "scroll to the bottom of this block" means and is
            // not the same as scrolling to the block.
            BlockEdge::Bottom => heights.start(index + 1) - viewport,
        });
        if view.apply(ScrollCause::ToLine(line)) {
            ctx.notify();
        }
    }

    /// Brings a block's first line to the top of the list: a finished one, or
    /// the open one, which is the item after them all.
    fn reveal_block_top(&mut self, pane: PaneId, block: BlockId, ctx: &mut ViewContext<Self>) {
        let (Some(view), Some(history)) = (self.pane_blocks(pane), self.terminal_blocks(pane, ctx))
        else {
            return;
        };
        let index = history
            .iter()
            .position(|finished| finished.id == block)
            .unwrap_or(history.len());
        let line = view.with_heights(|heights| heights.start(index));
        if view.apply(ScrollCause::ToLine(line)) {
            ctx.notify();
        }
    }

    /// Puts the block's command line back in the pane's composer, unsent.
    ///
    /// Unsent, and inserted at the caret rather than over whatever is in the
    /// field. Running it outright is a thing a menu should not do to a shell —
    /// the command may be the `rm` somebody opened the menu to read — and
    /// replacing the line would throw away a half-typed one. In the ordinary
    /// case the field is empty and the two are the same thing.
    fn rerun_block_command(&mut self, ctx: &mut ViewContext<Self>) {
        let Some((pane, block)) = self.block_target() else {
            return;
        };
        let Some(command) = self
            .block_facts(pane, block, ctx)
            .and_then(|facts| facts.command)
        else {
            return;
        };
        self.type_into_input(pane, &command, ctx);
        // Where a person is about to type is where they should be looking.
        if let Some(view) = self.pane_blocks(pane) {
            view.apply(ScrollCause::Submit);
        }
    }

    /// Sends every resume line a restore left in a composer that nobody has
    /// touched since, as though Enter had been pressed in each.
    ///
    /// Only those. A field whose text is not the line the restore typed is
    /// one a person has started editing — a flag added, the line cleared, a
    /// different command — and a press meant for "the agents Crook brought
    /// back" must not send what somebody is halfway through writing. A pane
    /// whose shell has not opened yet keeps its line and its offer, for a
    /// press once it has.
    fn resume_every_agent(&mut self, ctx: &mut ViewContext<Self>) {
        for pane in self.waiting_resumes() {
            let Some((terminal, _)) = self.terminal(pane, ctx) else {
                continue;
            };
            let Some(input) = self.inputs.get(&pane) else {
                continue;
            };
            // The field's own Enter: the line leaves the field for the
            // shell's history as well as the shell, which is where a person
            // pressing Up afterwards expects to find it.
            let Some(sent) = input.apply(crate::input_keys::Intent::Submit, &self.clipboard) else {
                continue;
            };
            self.resume_offers.remove(&pane);
            if terminal.submit(&sent)
                && let Some(blocks) = self.pane_blocks(pane)
            {
                blocks.apply(ScrollCause::Submit);
            }
        }
        ctx.notify();
    }

    /// The panes whose fields still hold their resume line exactly as a
    /// restore typed it, in the strip's order.
    fn waiting_resumes(&self) -> Vec<PaneId> {
        self.tabs
            .panes()
            .map(|(_, pane)| pane.id())
            .filter(|pane| {
                self.resume_offers
                    .get(pane)
                    .zip(self.inputs.get(pane))
                    .is_some_and(|(line, input)| input.editor().text() == line)
            })
            .collect()
    }

    /// Makes the worktree the creator describes, and opens a pane in it.
    ///
    /// With an agent picked, its line goes into that pane's composer once
    /// the pane is there — and is sent only when `send`, which is the Start
    /// button and nothing else.
    fn create_worktree(&mut self, send: bool, ctx: &mut ViewContext<Self>) {
        self.make_worktree(send, None, ctx);
    }

    /// What the creator's Create does, on `branch` as it is rather than a new
    /// branch: Check out, under the sentence saying the name is taken. Start's
    /// own press is not repeated — the line goes to the composer, to be run
    /// when somebody has seen which branch it is running on.
    fn check_out_worktree(&mut self, branch: String, ctx: &mut ViewContext<Self>) {
        self.make_worktree(false, Some(branch), ctx);
    }

    /// Makes the creator's checkout — on a new branch, or on `existing` — and
    /// opens a tab in it.
    fn make_worktree(&mut self, send: bool, existing: Option<String>, ctx: &mut ViewContext<Self>) {
        if self.tab_menu.working {
            return;
        }

        let branch = existing.clone().unwrap_or_else(|| {
            self.worktree_branch()
                .map(|field| field.editor().text().trim().to_owned())
                .unwrap_or_default()
        });
        let (Some(repository), Some(path)) = (
            self.tab_menu.pane_directory.clone(),
            super::tab_menu::checkout_for(self),
        ) else {
            // The one thing the creator can be missing is a name, and the
            // field says so more usefully than a sentence would.
            self.tab_menu.problem = Some("A worktree needs a branch name.".to_owned());
            ctx.notify();
            return;
        };
        // `None` for the tab's own `HEAD`, which is `add`'s own default and
        // so the commit this started every branch from before it asked.
        let base = self
            .tab_menu
            .bases
            .get(self.tab_menu.base)
            .and_then(|base| base.reference.clone());
        // Made now, from what the creator says now, rather than when the
        // checkout lands: the fields are cleared by the next creator, and a
        // line made later could be made from somebody else's prompt.
        let launch = self.tab_menu.picked().and_then(|installed| {
            let prompt = match self.worktree_prompt() {
                Some(prompt) if self.tab_menu.asks_for_a_prompt() => {
                    prompt.editor().text().to_owned()
                }
                _ => String::new(),
            };
            installed.launch_line(&prompt)
        });

        self.tab_menu.working = true;
        self.tab_menu.problem = None;
        self.start_chomping(ctx);
        ctx.notify();

        let opened_on = self.tab_menu.tab;
        let opening = self.tab_menu.opening;
        // Which question the press was an answer to, for Start's sake below.
        let pressed_in = self.tab_menu.epoch;
        let made = ctx.background().spawn({
            let path = path.clone();
            let held = self.held.clone();
            async move {
                match existing {
                    Some(_) => held.check_out_existing(&repository, &path, &branch),
                    None => held.make_checkout(&repository, &path, &branch, base.as_deref()),
                }
            }
        });

        ctx.spawn(made, move |workspace, made, ctx| {
            // The menu this was asked for may have been taken down, or opened
            // on another tab or again on this one, while git was checking a
            // working tree out. The
            // checkout still happened and the tab still opens — that is what
            // was asked for — but the *dialog's* state belongs to the menu
            // that asked, and writing "working = false" or a failure into a
            // different one is writing into somebody else's question.
            let answering =
                workspace.tab_menu.tab == opened_on && workspace.tab_menu.opening == opening;
            // Start's press stands only while the creator it was made in is
            // still up. A Cancel, or the menu going away, while git was
            // working is a person who changed their mind, and the line waits
            // in the composer for them to decide. The epoch as well as the
            // mode, because the mode cannot tell that creator from one opened
            // after the Cancel — `n` on the list, or the row — which is the
            // same face on a question the press was never made in.
            let send = send
                && answering
                && workspace.tab_menu.epoch == pressed_in
                && workspace.tab_menu.mode == WorktreeMode::Creating;
            if answering {
                workspace.tab_menu.working = false;
            }
            match made {
                // Creating one opens it, which is the whole point: a worktree
                // nobody is working in is a directory.
                Ok(included) => {
                    if answering {
                        workspace.close_tab_menu(ctx);
                    }
                    // In the group of the tab it was asked for, which is what
                    // `open_tab_in_group_of` falls back out of if that tab has
                    // closed in the meantime.
                    match opened_on {
                        Some(tab) => workspace.open_tab_in_group_of(tab, path.clone(), ctx),
                        None => workspace.open_tab_in(path.clone(), ctx),
                    };
                    // Held once its pane is in it, and from then on until no
                    // pane in the window is.
                    workspace.held.opened(&path);
                    // `open_tab_in…` makes the new tab's pane the focused
                    // one, so that is the pane the line is for.
                    if let Some(line) = launch
                        && let Some(pane) = workspace.tabs.focused_pane_id()
                    {
                        workspace.hand_line_to(pane, &line, send, ctx);
                    }
                    // Only to somebody still waiting on the creator. A menu
                    // popping up over whatever they have moved on to would be
                    // an interruption about a question they have stopped
                    // asking, and the log already has it.
                    if answering && let Some(problem) = included.problem() {
                        workspace.say_what_a_checkout_lacks(problem, ctx);
                    }
                }
                Err(problem) => {
                    if !answering {
                        log::warn!("a worktree nobody is waiting for failed: {problem}");
                    } else if let crate::git::worktree::Error::BranchExists { branch } = &problem {
                        // Nobody has it out, so it can be picked up as it is:
                        // what a task finished before it landed leaves.
                        workspace.say_the_branch_exists(branch, ctx);
                    } else {
                        workspace.tab_menu.problem = Some(problem.to_string());
                        ctx.notify();
                    }
                }
            }
        })
        .detach();
    }

    /// Opens the worktree menu on the tab a checkout was just opened in, with
    /// `problem` — what `.worktreeinclude` asked for and did not get — under
    /// its list.
    ///
    /// The creator closes the moment its checkout is made, so the sentence
    /// cannot go where the creator's own refusals go; it goes on the same menu
    /// opened on the *new* tab, whose list marks that checkout as this tab's,
    /// which is the closest place to the press that asked. Only for a problem:
    /// the menu takes the keyboard, and one that came back after every
    /// checkout to say the copy went fine would take it from the tab a person
    /// had just asked for, every time, to tell them nothing.
    fn say_what_a_checkout_lacks(&mut self, problem: String, ctx: &mut ViewContext<Self>) {
        self.open_tab_menu(self.tabs.active_id(), ctx);
        if self.tab_menu.is_open() {
            self.tab_menu.problem = Some(problem);
            ctx.notify();
        }
    }

    /// Puts an agent's launch line in a new pane's composer, and sends it
    /// when `send`.
    ///
    /// Sending is what Enter on the composer does — the line taken out of
    /// the field into its history, and handed to
    /// [`TerminalHandle::submit`] — so a line started by Start is one the
    /// shell's history, the block list and Up all see the way they see one a
    /// person typed. A pane whose shell is not there to take it keeps the
    /// line in the composer instead of losing it: the person pressed for the
    /// agent to start, and it can still start on the next Enter.
    fn hand_line_to(&mut self, pane: PaneId, line: &str, send: bool, ctx: &mut ViewContext<Self>) {
        self.type_into_input(pane, line, ctx);
        if !send {
            return;
        }
        let Some((terminal, _)) = self.terminal(pane, ctx) else {
            log::warn!("a new tab has no shell yet, so its agent's line is left in the composer");
            return;
        };
        let Some(input) = self.inputs.get(&pane) else {
            return;
        };
        let Some(sent) = input.apply(crate::input_keys::Intent::Submit, &self.clipboard) else {
            return;
        };
        if !terminal.submit(&sent) {
            input.edit(|editor| editor.insert(&sent));
        }
        ctx.notify();
    }

    /// Asks about removing one, and counts what is in it while it asks.
    fn ask_about_removing(&mut self, index: usize, ctx: &mut ViewContext<Self>) {
        let Some(worktree) = self.tab_menu.worktrees().get(index) else {
            return;
        };
        let path = worktree.path.clone();

        let epoch = self.tab_menu.next_epoch();
        self.tab_menu.mode = WorktreeMode::Removing {
            index,
            local: Looked::NotYet,
            refused: false,
        };
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        self.start_chomping(ctx);
        ctx.notify();

        let counting = ctx.background().spawn({
            let path = path.clone();
            async move { crate::git::worktree::local_work(&path) }
        });

        ctx.spawn(counting, move |workspace, counted, ctx| {
            // Only into the question that asked it. A count that arrived after
            // the person had gone back to the list would put a line under a
            // heading that is no longer there.
            if workspace.tab_menu.epoch != epoch {
                return;
            }
            if let WorktreeMode::Removing { local, .. } = &mut workspace.tab_menu.mode {
                *local = match counted {
                    Ok(local) => Looked::Found(local),
                    Err(problem) => {
                        log::warn!("could not look in {}: {problem}", path.display());
                        Looked::Unknown
                    }
                };
                ctx.notify();
            }
        })
        .detach();
    }

    /// Asks about removing `free` — every free checkout, or the ones among
    /// them whose work has landed — and looks in each of them while it asks.
    ///
    /// The looking is what makes the question answerable: which of them git
    /// will actually let go is not a fact the list carries, and a face that
    /// named all six and then removed four would have asked about something
    /// other than what it did. A checkout whose work has landed is looked in
    /// all the same: the proof is about its commits, and says nothing about
    /// a file somebody left in it since.
    fn ask_about_tidying(&mut self, free: Vec<(PathBuf, String)>, ctx: &mut ViewContext<Self>) {
        if free.is_empty() {
            return;
        }

        let epoch = self.tab_menu.next_epoch();
        self.tab_menu.mode = WorktreeMode::Tidying;
        self.tab_menu.sweep = Sweep::Counting {
            looked: 0,
            of: free.len(),
        };
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        self.start_chomping(ctx);
        ctx.notify();

        self.look_in_next(free.into(), Vec::new(), Vec::new(), Vec::new(), epoch, ctx);
    }

    /// Looks in the next free checkout, and then the one after it.
    ///
    /// One `git status` per step rather than all of them in one background
    /// task, so that each answer lands on its own and the face can say how
    /// many have come back. Six of them used to be one wait with one sentence
    /// over it, and a sentence that does not change for as long as six
    /// `git status` calls take is what a hang looks like.
    ///
    /// A step that lands on a menu that has moved on asks git for nothing
    /// more: the person walked back to the list, or opened the sweep again,
    /// and the answers would go nowhere.
    fn look_in_next(
        &mut self,
        mut remaining: std::collections::VecDeque<(PathBuf, String)>,
        mut going: Vec<Going>,
        mut kept: Vec<String>,
        mut submodules: Vec<String>,
        epoch: u64,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some((path, label)) = remaining.pop_front() else {
            self.tab_menu.sweep = Sweep::Ready {
                going,
                kept,
                submodules,
            };
            ctx.notify();
            return;
        };

        let looking = ctx.background().spawn({
            let path = path.clone();
            async move { crate::git::worktree::local_work(&path) }
        });

        ctx.spawn(looking, move |workspace, local, ctx| {
            if workspace.tab_menu.epoch != epoch {
                return;
            }
            match local {
                // Modified or untracked files are what `git worktree remove`
                // refuses over, so a checkout holding either is one this face
                // leaves alone rather than one it offers to force past — see
                // the module's header. A checkout git would not answer about
                // at all is kept for the same reason, one step further out.
                Ok(local) if !local.blocks_removal() => going.push(Going { path, label, local }),
                // Not work, and git refuses it all the same: a submodule is
                // checked out in it, or its repository is still kept there.
                // Kept, and kept apart, to say so.
                Ok(local) if !local.holds_work() => {
                    submodules.push(label.clone());
                    kept.push(label);
                }
                Ok(_) => kept.push(label),
                Err(problem) => {
                    log::warn!("could not look in {}: {problem}", path.display());
                    kept.push(label);
                }
            }
            if let Sweep::Counting { looked, .. } = &mut workspace.tab_menu.sweep {
                *looked += 1;
                ctx.notify();
            }
            workspace.look_in_next(remaining, going, kept, submodules, epoch, ctx);
        })
        .detach();
    }

    /// Removes the checkouts the sweep is about, one after another.
    ///
    /// Sequential rather than at once, because `git worktree remove` writes
    /// the same `.git/worktrees` directory every time and two of them racing
    /// over it is a repository somebody has to repair by hand. And one
    /// background task per checkout rather than one for the lot, so that each
    /// removal lands on its own: the face moves the pirate along one pellet,
    /// names the next branch, and — if Stop has been pressed in the meantime
    /// — asks git for nothing more.
    fn tidy_worktrees(&mut self, ctx: &mut ViewContext<Self>) {
        let Sweep::Ready { going, .. } = &self.tab_menu.sweep else {
            return;
        };
        if going.is_empty() {
            return;
        }
        let Some(repository) = self.tab_menu.pane_directory.clone() else {
            return;
        };
        let remaining: std::collections::VecDeque<Going> = going.iter().cloned().collect();

        let epoch = self.tab_menu.next_epoch();
        self.tab_menu.sweep = Sweep::Removing {
            done: 0,
            of: remaining.len(),
            current: remaining.front().map(|going| going.label.clone()),
            stopping: false,
        };
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        self.start_chomping(ctx);
        ctx.notify();

        self.remove_next(repository, remaining, Tally::default(), epoch, ctx);
    }

    /// Removes the next checkout of a sweep, and then the one after it,
    /// counting in `tally` what it will have to say when it ends.
    ///
    /// Never forced, and one refusal does not stop the others: a checkout
    /// somebody started working in between the counting and the button is a
    /// checkout to leave standing, not a reason to abandon the five that are
    /// finished.
    ///
    /// The chain runs to the end whether or not the menu is still up — the
    /// removals were asked for, and closing a popup is not a way of asking
    /// for them back — with one exception: the face's own Stop, which is the
    /// one gesture that means exactly that. What the chain never does is
    /// write into a menu that has moved on to another question.
    fn remove_next(
        &mut self,
        repository: PathBuf,
        mut remaining: std::collections::VecDeque<Going>,
        mut tally: Tally,
        epoch: u64,
        ctx: &mut ViewContext<Self>,
    ) {
        let answering = self.tab_menu.epoch == epoch;
        let stopped =
            answering && matches!(self.tab_menu.sweep, Sweep::Removing { stopping: true, .. });

        let next = if stopped { None } else { remaining.pop_front() };
        let Some(going) = next else {
            if !answering {
                return;
            }
            let (done, of) = match self.tab_menu.sweep {
                Sweep::Removing { done, of, .. } => (done, of),
                _ => (0, 0),
            };

            // Back to the list, which has to be read again: the things it was
            // listing are gone. What is left is git's answer rather than this
            // handler's arithmetic, which is the only one that cannot be wrong.
            if let Some(tab) = self.tab_menu.tab {
                self.tab_menu.tab = None;
                self.open_tab_menu(tab, ctx);
            }

            // Said after the list has been asked for, because opening the menu
            // clears the line — and said as a count rather than as git's own
            // words, which are about one checkout and there were several. The
            // log has each of them.
            let mut sentences = Vec::new();
            if stopped {
                sentences.push(format!("Stopped after {done} of {of}."));
            }
            match tally.in_use {
                0 => {}
                1 => sentences.push("One checkout is in use now and was kept.".to_owned()),
                in_use => {
                    sentences.push(format!("{in_use} checkouts are in use now and were kept."));
                }
            }
            let left =
                super::tab_menu::swept_but_left(&tally.left_behind, self.tab_menu.store.as_deref());
            let folder = left.as_ref().and_then(|(_, folder)| folder.clone());
            if let Some((said, _)) = left {
                sentences.push(said);
            }
            match tally.refused {
                0 => {}
                1 => sentences.push("One checkout would not go; the log says why.".to_owned()),
                refused => {
                    sentences.push(format!(
                        "{refused} checkouts would not go; the log says why."
                    ));
                }
            }
            if !sentences.is_empty() {
                self.tab_menu.say_left_behind(sentences.join(" "), folder);
                ctx.notify();
            }
            return;
        };

        // Where the panes are is asked again at each step rather than once
        // when the list was made: the chain runs on after the popup closes,
        // for minutes when there is a build in each checkout, and a pane can
        // walk into one of these while the ones ahead of it are going.
        let panes: Vec<PathBuf> = self
            .pane_directories()
            .into_iter()
            .map(|(_, directory)| directory)
            .collect();
        let release = !self.held.keeps(&going.path);
        let removing = ctx.background().spawn({
            let repository = repository.clone();
            let path = going.path.clone();
            let store = self.tab_menu.store.clone();
            async move {
                remove_unless_in_use(&repository, &path, &panes, release, false, store.as_deref())
            }
        });

        // The pirate moves past one it leaves standing as past one that went.
        ctx.spawn(removing, move |workspace, removed, ctx| {
            match removed {
                Ok(Removal::Gone) => {}
                Ok(Removal::InUse) => {
                    log::info!(
                        "{} was kept: a pane is working in it now",
                        going.path.display()
                    );
                    tally.in_use += 1;
                }
                Err(crate::git::worktree::Error::PartlyRemoved { path, message }) => {
                    log::warn!(
                        "{} was removed, but files are left in {}: {message}",
                        going.label,
                        path.display()
                    );
                    tally.left_behind.push((going.label, path));
                }
                Err(problem) => {
                    log::warn!("{} was not removed: {problem}", going.path.display());
                    tally.refused += 1;
                }
            }
            if workspace.tab_menu.epoch == epoch
                && let Sweep::Removing { done, current, .. } = &mut workspace.tab_menu.sweep
            {
                *done += 1;
                *current = remaining.front().map(|going| going.label.clone());
                ctx.notify();
            }
            workspace.remove_next(repository, remaining, tally, epoch, ctx);
        })
        .detach();
    }

    /// Removes the checkout the confirmation is about.
    fn remove_worktree(&mut self, force: bool, ctx: &mut ViewContext<Self>) {
        let WorktreeMode::Removing { index, .. } = self.tab_menu.mode else {
            return;
        };
        if self.tab_menu.working {
            return;
        }
        let (Some(worktree), Some(repository)) = (
            self.tab_menu.worktrees().get(index),
            self.tab_menu.pane_directory.clone(),
        ) else {
            return;
        };
        let path = worktree.path.clone();
        let label = super::tab_menu::branch_label(worktree);

        self.tab_menu.working = true;
        self.tab_menu.problem = None;
        self.start_chomping(ctx);
        ctx.notify();

        let asked_about = index;
        let opened_on = self.tab_menu.tab;
        let opening = self.tab_menu.opening;
        // Where the panes are is asked at the press rather than trusted to
        // the × that led here. The × is offered for a checkout nothing is
        // working in, and a pane can arrive while the question is up — a
        // shell's `cd`, a tab the control socket opened — with no lock behind
        // it. That holds for a forced removal too, which would take modified
        // files with it.
        let panes: Vec<PathBuf> = self
            .pane_directories()
            .into_iter()
            .map(|(_, directory)| directory)
            .collect();
        let release = !self.held.keeps(&path);
        let removed = ctx.background().spawn({
            let path = path.clone();
            let store = self.tab_menu.store.clone();
            async move {
                remove_unless_in_use(&repository, &path, &panes, release, force, store.as_deref())
            }
        });

        ctx.spawn(removed, move |workspace, removed, ctx| {
            // The same tab is not the same menu: this one may have been taken
            // down and opened again while git was at it. See `opening`.
            if workspace.tab_menu.tab != opened_on || workspace.tab_menu.opening != opening {
                match removed {
                    Ok(Removal::Gone) => {}
                    Ok(Removal::InUse) => {
                        log::info!("{label} was kept: a pane is working in it now")
                    }
                    Err(crate::git::worktree::Error::PartlyRemoved { path, message }) => {
                        log::warn!(
                            "{label} was removed, but files are left in {}: {message}",
                            path.display()
                        );
                    }
                    Err(problem) => log::warn!("a removal nobody is waiting for failed: {problem}"),
                }
                return;
            }
            workspace.tab_menu.working = false;
            match removed {
                Ok(Removal::Gone) => {
                    // Back to the list, which has to be read again: the thing
                    // it was listing is gone.
                    if let Some(tab) = workspace.tab_menu.tab {
                        workspace.tab_menu.tab = None;
                        workspace.open_tab_menu(tab, ctx);
                    }
                }
                // Back to the list too, saying why: staying on the
                // confirmation would leave a Remove button that can do nothing
                // while the pane is there. The list compares spellings, so it
                // can still offer a checkout a pane reached through a link;
                // pressing × again gets the same answer.
                Ok(Removal::InUse) => {
                    if let Some(tab) = workspace.tab_menu.tab {
                        workspace.tab_menu.tab = None;
                        workspace.open_tab_menu(tab, ctx);
                    }
                    workspace.tab_menu.problem =
                        Some(format!("{label} is in use now and was kept."));
                    ctx.notify();
                }
                // Gone as far as git is concerned, so back to the list as for
                // one that went — the confirmation's checkout is not on it any
                // more — saying where the files git could not delete are.
                Err(crate::git::worktree::Error::PartlyRemoved { path, message }) => {
                    log::warn!(
                        "{label} was removed, but files are left in {}: {message}",
                        path.display()
                    );
                    if let Some(tab) = workspace.tab_menu.tab {
                        workspace.tab_menu.tab = None;
                        workspace.open_tab_menu(tab, ctx);
                    }
                    workspace.tab_menu.say_left_behind(
                        super::tab_menu::partly_removed(&label, &path),
                        Some(path),
                    );
                    ctx.notify();
                }
                // The one refusal that is a question rather than an error:
                // there is work in there, and the person can still say yes.
                // Marked on the confirmation that *asked* — `refused` is what
                // turns the button into the one that deletes anyway, and
                // setting it on whichever confirmation happens to be up would
                // arm that button over a checkout git never objected to.
                Err(crate::git::worktree::Error::HoldsLocalWork { .. }) => {
                    if let WorktreeMode::Removing { index, refused, .. } =
                        &mut workspace.tab_menu.mode
                        && *index == asked_about
                    {
                        *refused = true;
                    }
                    ctx.notify();
                }
                Err(problem) => {
                    workspace.tab_menu.problem = Some(problem.to_string());
                    ctx.notify();
                }
            }
        })
        .detach();
    }

    /// Deletes the branches the menu is asking about, each proved again
    /// first, and goes back to the list saying what happened.
    ///
    /// One background task for all of them, because the proof is one pass
    /// for all of them — see [`crate::git::worktree::delete_branches`] — and
    /// each deletion after it is a moment. Like a removal, it runs to the end
    /// whether or not the menu is still up, and says what it did only to the
    /// menu that asked.
    fn delete_landed_branches(&mut self, ctx: &mut ViewContext<Self>) {
        if self.tab_menu.mode != WorktreeMode::Pruning {
            return;
        }
        let Pruning::Ready { going, .. } = &self.tab_menu.pruning else {
            return;
        };
        if going.is_empty() {
            return;
        }
        let Some(repository) = self.tab_menu.pane_directory.clone() else {
            return;
        };
        let going = going.clone();

        self.tab_menu.next_epoch();
        self.tab_menu.pruning = Pruning::Deleting { of: going.len() };
        self.tab_menu.problem = None;
        self.tab_menu.forget_hover_state();
        self.start_chomping(ctx);
        ctx.notify();

        let tab = self.tab_menu.tab;
        let opening = self.tab_menu.opening;
        let deleting = ctx
            .background()
            .spawn(async move { crate::git::worktree::delete_branches(&repository, &going) });
        ctx.spawn(deleting, move |workspace, deleted, ctx| {
            let report = super::tab_menu::pruned(&deleted);
            if workspace.tab_menu.tab != tab || workspace.tab_menu.opening != opening {
                log::info!("branches deleted with nobody waiting: {report}");
                return;
            }
            // Back to the list, read again: the rows it offered are gone.
            if let Some(tab) = tab {
                workspace.tab_menu.tab = None;
                workspace.open_tab_menu(tab, ctx);
            }
            workspace.tab_menu.problem = Some(report);
            ctx.notify();
        })
        .detach();
    }

    /// Asks about finishing the task in the checkout `pane` is in — or about
    /// discarding it — and looks at the checkout while it asks.
    ///
    /// The question is a face of the worktree menu, hanging off the tab's own
    /// menu where the worktree list would, because it is that list's kind of
    /// question: about a checkout, answered by git on the background pool.
    fn ask_about_finishing(&mut self, pane: PaneId, discard: bool, ctx: &mut ViewContext<Self>) {
        let (Some(tab), Some(store)) = (self.tabs.tab_of(pane), self.worktrees_directory.clone())
        else {
            return;
        };
        let Some(directory) = self
            .tabs
            .pane(pane)
            .and_then(|pane| pane.session().working_directory.clone())
        else {
            return;
        };

        self.open_tab_menu_at(tab, directory.clone(), ctx);
        // Refused where the panel draws no row for the tab, and then there is
        // nowhere to ask.
        if self.tab_menu.tab != Some(tab) {
            return;
        }
        self.tab_menu.mode = WorktreeMode::Finishing {
            discard,
            losing: false,
        };
        self.tab_menu.finishing = Finishing::Looking;
        let epoch = self.tab_menu.epoch;
        ctx.notify();

        let reading = ctx
            .background()
            .spawn(async move { super::finish::read_plan(&directory, &store) });
        ctx.spawn(reading, move |workspace, plan, ctx| {
            if workspace.tab_menu.epoch != epoch {
                return;
            }
            workspace.tab_menu.finishing = match plan {
                Ok(plan) => Finishing::Ready(Box::new(plan)),
                Err(problem) => Finishing::Failed(problem),
            };
            ctx.notify();
        })
        .detach();
    }

    /// Looks at the checkout the question about a task is about again, and
    /// does what `again` says with what the second look finds.
    ///
    /// Only while that question is up and showing a plan to compare with —
    /// not while it is still making its first, and not while a press is being
    /// checked. Each look replaces any before it that has not landed. A press
    /// shows the question as being checked, with its button inert, until the
    /// look comes back; a refresh leaves the question as it is and swaps what
    /// it says when the answer lands.
    fn look_at_the_task_again(&mut self, again: Again, ctx: &mut ViewContext<Self>) {
        let WorktreeMode::Finishing { discard, losing } = self.tab_menu.mode else {
            return;
        };
        let (true, Finishing::Ready(plan), Some(store)) = (
            self.tab_menu.is_open(),
            &self.tab_menu.finishing,
            self.worktrees_directory.clone(),
        ) else {
            return;
        };
        let shown = (**plan).clone();
        let directory = shown.checkout().path.clone();

        let epoch = self.tab_menu.epoch;
        self.tab_menu.look = self.tab_menu.look.wrapping_add(1);
        let look = self.tab_menu.look;
        if again != Again::Refresh {
            self.tab_menu.finishing = Finishing::Checking(Box::new(shown.clone()));
            self.tab_menu.problem = None;
            self.tab_menu.forget_hover_state();
            self.start_chomping(ctx);
            ctx.notify();
        }

        let reading = ctx
            .background()
            .spawn(async move { super::finish::read_plan(&directory, &store) });
        ctx.spawn(reading, move |workspace, fresh, ctx| {
            if workspace.tab_menu.epoch != epoch
                || workspace.tab_menu.look != look
                || workspace.tab_menu.mode != (WorktreeMode::Finishing { discard, losing })
            {
                return;
            }
            let fresh = match fresh {
                Ok(fresh) => fresh,
                Err(problem) => {
                    workspace.tab_menu.finishing = Finishing::Failed(problem);
                    ctx.notify();
                    return;
                }
            };
            match again {
                Again::Refresh => {}
                Again::Review => {
                    workspace.tab_menu.mode = WorktreeMode::Finishing {
                        discard: true,
                        losing: true,
                    };
                    workspace.tab_menu.forget_hover_state();
                }
                Again::CarryOut => {
                    if !shown.holds_the_same(&fresh, discard) {
                        workspace.tab_menu.problem = Some(
                            "It changed while the question was up, so nothing was done. This is \
                             what it holds now."
                                .to_owned(),
                        );
                    } else if super::finish::refusal(workspace, &fresh, discard).is_none() {
                        workspace.carry_out_task(fresh, discard, losing, ctx);
                        return;
                    }
                }
            }
            workspace.tab_menu.finishing = Finishing::Ready(Box::new(fresh));
            ctx.notify();
        })
        .detach();
    }

    /// Looks at a task's checkout again when `pane`, one of the panes working
    /// in it, has just stopped — the first of the three looks
    /// [`super::finish`] describes.
    fn look_again_after(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Finishing::Ready(plan) = &self.tab_menu.finishing else {
            return;
        };
        let directory = self
            .tabs
            .pane(pane)
            .and_then(|pane| pane.session().working_directory.as_deref());
        if super::tab_menu::holding(&plan.worktrees, directory) == Some(plan.index) {
            self.look_at_the_task_again(Again::Refresh, ctx);
        }
    }

    /// Answers the press of the question about a task: looks at the checkout
    /// again, and carries the question out if it still says what will happen.
    ///
    /// Refused while the question has a refusal on it, which is what keeps a
    /// key from doing what the inert button would not.
    ///
    /// `discard` is which of the two was pressed, and it has to be the one
    /// being asked: a Finish that arrived while Discard's second question was
    /// up would otherwise carry out the Discard.
    fn finish_task(&mut self, discard: bool, ctx: &mut ViewContext<Self>) {
        let WorktreeMode::Finishing {
            discard: asked,
            losing,
        } = self.tab_menu.mode
        else {
            return;
        };
        // Discard acts from its second question only, the one that named
        // what it loses.
        if asked != discard || (discard && !losing) {
            return;
        }
        let Finishing::Ready(plan) = &self.tab_menu.finishing else {
            return;
        };
        if super::finish::refusal(self, plan, discard).is_some() {
            return;
        }
        self.look_at_the_task_again(Again::CarryOut, ctx);
    }

    /// Does what the question about a task said, once a second look has
    /// found the checkout as it said: closes what is working in the
    /// checkout, removes it, and deletes its branch or keeps it.
    ///
    /// The panes close here, before git is asked for anything, and the menu
    /// moves to a tab in the main checkout to say how it went — see
    /// [`super::finish`] for why in that order.
    fn carry_out_task(
        &mut self,
        plan: super::finish::Plan,
        discard: bool,
        losing: bool,
        ctx: &mut ViewContext<Self>,
    ) {
        let closing: Vec<PaneId> = super::finish::panes_in(self, &plan)
            .into_iter()
            .map(|(pane, _)| pane)
            .collect();

        // Somewhere to be once they have closed, found before they do: a pane
        // already in the main checkout, or a tab opened there. A repository
        // whose main entry is bare has no directory to open one in, and then
        // the window only has to be kept from closing with its last tab.
        let landing = match super::finish::pane_in_main(self, &plan, &closing) {
            Some(pane) => {
                self.apply(TabAction::FocusPane(pane), ctx);
                self.tabs.tab_of(pane)
            }
            None => match super::finish::main_directory(&plan) {
                Some(directory) => {
                    self.open_tab_in(directory, ctx);
                    Some(self.tabs.active_id())
                }
                None => {
                    if self
                        .tabs
                        .panes()
                        .all(|(_, pane)| closing.contains(&pane.id()))
                    {
                        self.apply(TabAction::New, ctx);
                    }
                    None
                }
            },
        };

        // Both menus hang off a row that is about to close.
        self.close_tab_context_menu(ctx);
        for pane in &closing {
            self.apply(TabAction::ClosePane(*pane), ctx);
        }

        let opening = landing.and_then(|tab| {
            self.open_tab_menu(tab, ctx);
            // Refused where the panel draws no row for the tab — one the
            // search does not answer for, say — and then the task is carried
            // out with nobody waiting, which the log says.
            if self.tab_menu.tab != Some(tab) {
                return None;
            }
            self.tab_menu.mode = WorktreeMode::Finishing { discard, losing };
            self.tab_menu.finishing = Finishing::Working(super::finish::under_way(&plan, discard));
            self.start_chomping(ctx);
            ctx.notify();
            Some(self.tab_menu.opening)
        });

        let repository = plan.main().path.clone();
        let store = self.worktrees_directory.clone();
        let doing = ctx.background().spawn(async move {
            super::finish::carry_out(&repository, &plan, discard, store.as_deref())
        });
        ctx.spawn(doing, move |workspace, done, ctx| {
            let Some(tab) = landing.filter(|tab| {
                workspace.tab_menu.tab == Some(*tab) && Some(workspace.tab_menu.opening) == opening
            }) else {
                log::info!("a task finished with nobody waiting: {}", done.report);
                return;
            };
            // Back to the list, read again, with what happened under it.
            workspace.tab_menu.tab = None;
            workspace.open_tab_menu(tab, ctx);
            workspace
                .tab_menu
                .say_left_behind(done.report, done.left_behind);
            ctx.notify();
        })
        .detach();
    }

    /// Whether the options menu is up.
    pub fn is_options_menu_open(&self) -> bool {
        self.menu.open
    }

    /// The model the strip reads its git facts out of.
    ///
    /// Exposed so a snapshot and a test can put known facts in front of the
    /// renderer with [`GitModel::record`]. Neither of them starts the gather
    /// chain, and a frame with no branch on any row would show nothing of what
    /// the options do.
    pub fn git(&self) -> &ModelHandle<GitModel> {
        &self.git
    }

    /// Replaces the options, saves them, and repaints what they changed.
    ///
    /// The one write path. Every menu click comes through here — so "the
    /// options changed" and "the file needs writing" and "the window is dirty"
    /// are one statement rather than three. What reaches the file is
    /// [`Self::persisted`] rather than `options`, which is the whole of how a
    /// command-line density stays out of it.
    pub fn set_options(&mut self, options: TabOptions, ctx: &mut ViewContext<Self>) {
        // An option set to what it already was repaints nothing. Clicking the
        // selected half of a segmented control is the ordinary way to do that.
        if options == self.options {
            return;
        }

        // An option that actually moved is a choice somebody made, and it ends
        // the command line's override of that option: from here on the file
        // learns it.
        self.overridden.clear(Overridden {
            density: options.density != self.options.density,
            granularity: options.granularity != self.options.granularity,
        });

        let sort_changed = options.sort_by_activity != self.options.sort_by_activity;
        self.options = options;
        let persisted = self.persisted();
        self.settings.set_tab_options(persisted);
        // At once, pointer on the list or not: the switch was just pressed,
        // and a list that waited to answer it would look like a switch that
        // did nothing.
        if sort_changed {
            self.follow_the_sort_option(ctx);
        }

        // Turning the card off takes down the one that is up, the way Warp's
        // settings-changed handler clears its sidecar rather than waiting for
        // a hover-out that may never come.
        if !options.show_details_on_hover {
            self.hovered_row = None;
        }

        let wants_diff = wants_diff_stats(options);
        self.git
            .update(ctx, |model, _| model.set_diff_stats_wanted(wants_diff));

        self.save_settings(ctx);
        ctx.notify();
    }

    /// Replaces the options that are not the tab strip's, saves them, and
    /// starts or stops whatever they gate.
    ///
    /// The mirror of [`Self::set_options`] for the other group, and it has one
    /// job that one does not: one of these switches is also a model's, so the
    /// model is told before the file is written. A person who changed what the
    /// next shell is started as has said so about the next shell, and waiting
    /// for a background save to land before acting on that would be the wrong
    /// order to do two things in.
    fn set_general(&mut self, general: GeneralOptions, ctx: &mut ViewContext<Self>) {
        if general == self.settings.general() {
            return;
        }

        let was = self.settings.general();
        self.settings.set_general(general);
        self.general_changed(was, ctx);
        self.save_settings(ctx);
        ctx.notify();
    }

    /// Starts or stops whatever the options that are not the tab strip's
    /// gate, now that they are no longer `was`: the half of
    /// [`Self::set_general`] that is not writing them down, and the whole of
    /// what another window's change to them does here.
    fn general_changed(&mut self, was: GeneralOptions, ctx: &mut ViewContext<Self>) {
        let general = self.settings.general();
        let was_still = was.motion.is_reduced(self.desktop_reduces_motion);
        let answering_off = was.answer_agents_from_crook && !general.answer_agents_from_crook;
        // Every question held goes back to the agent's own prompt as a pass,
        // and the card up on one turns to say so: the switch says this window
        // takes no questions, and one it already holds is one it would
        // otherwise go on answering.
        if answering_off && !self.asks.is_empty() {
            self.asks.end_all(crate::control::ask::Cause::AnsweringOff);
            self.asks_changed(ctx);
        }
        // The shells already running keep the startup they were given; there is
        // no way to read a file into a shell that has drawn its prompt. This
        // decides the next one opened.
        self.terminals
            .update(ctx, |model, _| model.set_shell_login(general.login_shell));
        crate::clipboard::use_primary(general.middle_click_paste);
        if self.motion_is_reduced() != was_still {
            self.apply_motion(ctx);
        }
    }

    /// Whether nothing in the window moves on its own: the "Motion" setting,
    /// with the desktop's word for [`Motion::System`](crate::settings::Motion::System).
    pub(crate) fn motion_is_reduced(&self) -> bool {
        self.general()
            .motion
            .is_reduced(self.desktop_reduces_motion)
    }

    /// Puts whether the window keeps still in force, after it changed.
    ///
    /// Every caret holds still or blinks from the next frame, which the
    /// caller asks for. A chain that moved something now kept still ends
    /// itself on its next tick, so there is nothing here to cancel; a chain
    /// for something allowed to move again is started, if the window on a
    /// desktop had asked for one.
    fn apply_motion(&mut self, ctx: &mut ViewContext<Self>) {
        let still = self.motion_is_reduced();
        crate::text_input::let_carets_blink(!still);
        if !still {
            self.start_breathing(ctx);
            self.start_blinking(ctx);
        }
    }

    /// Asks the desktop, on the pool, whether it asks for less motion. See
    /// [`crate::motion`]. Never from a test, whose answer would be the
    /// machine's running the suite.
    pub fn ask_the_desktop_about_motion(&self, ctx: &mut ViewContext<Self>) {
        if cfg!(test) {
            return;
        }
        let asking = ctx
            .background()
            .spawn(async move { crate::motion::desktop_reduces_motion() });
        ctx.spawn(asking, |workspace, answer, ctx| {
            workspace.adopt_desktop_motion(answer, ctx);
        })
        .detach();
    }

    /// Writes the keybindings file an edit asked for, on the background pool.
    ///
    /// The same arrangement the settings are saved by, for the same two
    /// reasons: writing a file is milliseconds that must not be spent on the
    /// frame, and two edits made in quick succession are two tasks racing to
    /// the same file, of which only the last one asked for may land.
    ///
    /// `None` is an edit that had nothing to write — a run with no
    /// configuration directory, or a file no edit may guess at — and both were
    /// reported where they were found.
    fn save_keybindings(&mut self, save: Option<PendingSave>, ctx: &mut ViewContext<Self>) {
        // Every edit not yet on disk goes with this save, in order: the last
        // save asked for is the one that writes, and one that carried only
        // its own edit lost the edit before it whenever that save was
        // overtaken. With nothing new, what is still waiting — a save that
        // failed or found the lock held — is tried again.
        match (save, self.unwritten_keybindings.as_mut()) {
            (Some(save), Some(unwritten)) => unwritten.then(save),
            (Some(save), None) => self.unwritten_keybindings = Some(save),
            (None, _) => {}
        }
        let Some(save) = self.unwritten_keybindings.clone() else {
            return;
        };
        let (count, epoch) = (save.edits(), self.keybindings_epoch);

        let asked_at = self.keybinding_saves.ask();
        let saves = self.keybinding_saves.clone();
        // A thread of its own, for the reason the settings' save has one.
        let written = on_a_thread("crook-keybindings-save", move || {
            saves.write_if_last(asked_at, || {
                save.write_blocking().map_err(|error| {
                    log::warn!("could not save the keybindings: {error:#}");
                    let busy = error.downcast_ref::<crate::settings::LockBusy>().is_some();
                    (format!("{error:#}"), busy)
                })
            })
        });
        ctx.spawn(written, move |workspace, outcome, ctx| {
            workspace.note_keybindings_written(outcome, epoch, count, ctx);
        })
        .detach();
    }

    /// Takes home what a keybindings save did: the edits it wrote are no
    /// longer waiting — unless the bindings were read afresh from the file
    /// since (`epoch`), when nothing of before is waiting anyway — and one
    /// that found the lock held is tried again shortly.
    fn note_keybindings_written(
        &mut self,
        outcome: Option<Result<(), (String, bool)>>,
        epoch: u64,
        count: usize,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(outcome) = outcome else {
            return;
        };
        if outcome.is_ok()
            && epoch == self.keybindings_epoch
            && let Some(unwritten) = self.unwritten_keybindings.as_mut()
            && !unwritten.written(count)
        {
            self.unwritten_keybindings = None;
        }
        if let Err((_, true)) = &outcome {
            ctx.spawn(after(SETTINGS_SAVE_RETRY), |workspace, (), ctx| {
                workspace.save_keybindings(None, ctx);
            })
            .detach();
        }
        self.note_keybindings_save(Some(outcome.map_err(|(why, _)| why)), ctx);
    }

    /// Starts in a density the command line asked for, without adopting it.
    ///
    /// The density goes into [`Self::options`], where every renderer reads it,
    /// and never into [`Self::settings`], which is what gets written. That is
    /// only half the promise: every menu click writes the *whole* options
    /// snapshot back, so [`Overridden`] is what keeps the override out of the
    /// saves that follow.
    pub fn override_density(&mut self, density: Density, ctx: &mut ViewContext<Self>) {
        self.override_with(ctx, Overridden::DENSITY, |options| {
            options.density = density
        });
    }

    /// Starts in a granularity the command line asked for, without adopting
    /// it. The same contract as [`Self::override_density`].
    pub fn override_granularity(&mut self, granularity: Granularity, ctx: &mut ViewContext<Self>) {
        self.override_with(ctx, Overridden::GRANULARITY, |options| {
            options.granularity = granularity
        });
    }

    /// Puts one option on screen and records that the file did not ask for it.
    fn override_with(
        &mut self,
        ctx: &mut ViewContext<Self>,
        flag: Overridden,
        set: impl FnOnce(&mut TabOptions),
    ) {
        let mut options = self.options;
        set(&mut options);
        if options == self.options {
            // Already what the file says. Nothing to keep out of it, and
            // claiming an override here would suppress a later real choice.
            return;
        }

        self.options = options;
        self.overridden.mark(flag);
        ctx.notify();
    }

    /// The options as the file should hold them.
    ///
    /// Everything the menu wrote, with every overridden option replaced by the
    /// value already on disk — which the `override_*` methods never touched,
    /// precisely so there is something to put back here.
    fn persisted(&self) -> TabOptions {
        if self.overridden.is_empty() {
            return self.options;
        }

        let saved = self.settings.tab_options();
        let mut options = self.options;
        if self.overridden.density {
            options.density = saved.density;
        }
        if self.overridden.granularity {
            options.granularity = saved.granularity;
        }
        options
    }

    /// Where the window's own controls land.
    ///
    /// The one call a renderer makes about window chrome. It answers "how
    /// much" and "which element owes it" together, so no view can get the
    /// second half right on the platform it was written on and wrong on the
    /// other two. Crook draws no controls of its own, so what this reserves is
    /// only ever room for the platform's — the traffic lights on macOS.
    ///
    /// Fullscreen is asked of the window itself on every frame, because macOS
    /// takes the traffic lights away there and the room reserved for them has
    /// to go with them. See [`WindowControls`](crate::window_controls).
    pub(super) fn window_insets(&self) -> LayoutInsets {
        let insets = self
            .control_layout
            .insets(WINDOW_CHROME, self.window.state().fullscreen)
            .split();
        // The room the platform paints its controls in goes to whoever has
        // the top-left corner: the leftmost column — the tabs, or with the
        // tabs hidden a docked column, the Themes panel or the Changes column
        // — and the header only when no column is up at all. Both docked
        // columns start with a strip whose left end is empty, which is where
        // the traffic lights are painted.
        if self.tabs_panel_is_showing() || self.panel.open || self.changes.open {
            insets
        } else {
            insets.without_panel()
        }
    }

    /// Who draws this window's controls.
    ///
    /// [`WINDOW_CHROME`], handed out from here so that a
    /// renderer asks the workspace about its window rather than reaching for a
    /// constant halfway down an element tree.
    pub(super) fn window_chrome(&self) -> WindowChrome {
        WINDOW_CHROME
    }

    /// Lays the header out for another platform's window controls, the way
    /// `--controls` asks.
    ///
    /// A way to look at a frame, like `--theme` and `--layout`: it changes
    /// what this build draws, never what it is. Nothing else moves — the
    /// window is still the one the real platform opened, and its own controls
    /// are still wherever that platform put them — so this is for a picture of
    /// a title bar, not for using one.
    pub fn override_control_layout(&mut self, layout: ControlLayout, ctx: &mut ViewContext<Self>) {
        self.control_layout = layout;
        ctx.notify();
    }

    /// Does what the header was asked to do as a title bar.
    ///
    /// Nothing here notifies but the question a close asks, and that is not
    /// an oversight: none of the rest changes anything Crook draws. What they
    /// change is the *window*, and the frame that has to follow — the room
    /// macOS's traffic lights give back in fullscreen — comes back through
    /// `Shell`, which watches the window's own state between frames.
    /// Repainting here would draw the state that was asked for a moment
    /// before the window manager decided whether to give it.
    fn apply_window_action(&mut self, action: WindowAction, ctx: &mut ViewContext<Self>) {
        match action {
            WindowAction::Drag => self.window.start_drag(),
            WindowAction::ToggleMaximized => self.window.toggle_maximized(),
            WindowAction::Minimize => self.window.minimize(),
            // The same request the last tab closing makes. There is one way to
            // end the process, and a title bar's close button is not a second
            // one — which is also why it asks on the terms a tab's × does.
            //
            // A close that asks also brings the window forward: the desktop
            // can close a window that is minimised or on another workspace,
            // and a question drawn where nobody can see it is a close that
            // seems to have done nothing. On a window that is already in
            // front it changes nothing.
            WindowAction::Close => {
                if self.ask_before(Close::Window, ctx) {
                    self.window.bring_forward();
                } else {
                    (self.quit)();
                }
            }
            WindowAction::Quit => self.close_now(Close::Window, ctx),
        }
    }

    /// Opens the options menu, for a run that was asked to start with it up.
    pub fn open_options_menu(&mut self, ctx: &mut ViewContext<Self>) {
        if self.menu.open {
            return;
        }
        self.menu.open = true;
        ctx.notify();
    }

    /// Where to press to pick the `index`th row of the panel up, and where to
    /// press to pick the `index`th group's whole block up.
    ///
    /// For `--carry`, which is how a picture is taken of a gesture nobody can
    /// hold still in an unattended run. Left of centre, which is inside every
    /// row and clear of the close button at its trailing edge; a block is
    /// gripped by its heading, which is the top of its box.
    pub fn panel_row_grip(&self, index: usize) -> Option<Vector2F> {
        let row = self.panel_drag.row(index)?;
        Some(vec2f(PANEL_GRIP_X, (row.start + row.end) / 2.))
    }

    /// See [`Self::panel_row_grip`].
    pub fn panel_block_grip(&self, index: usize) -> Option<Vector2F> {
        let block = self.panel_drag.block(index)?;
        Some(vec2f(PANEL_GRIP_X, block.start + PANEL_HEADING_GRIP))
    }

    /// Arms the detail card on the first row, for a run that was asked to start
    /// with it up.
    ///
    /// The same path a pointer arriving on the row takes, so a snapshot of it
    /// is a snapshot of the real thing rather than of a second code path.
    pub fn hover_first_row(&mut self, ctx: &mut ViewContext<Self>) {
        let Some((_, pane)) = self.tabs.rows(self.options.granularity).first().copied() else {
            // Unreachable: the strip refuses to empty itself.
            return;
        };
        self.hover_row(pane, true, ctx);
    }

    /// Says that [`Self::start_terminals`] is coming after the next frame.
    ///
    /// The frame measures every pane, and the shells then open at the grids
    /// the panes hold rather than at eighty by twenty-four: a startup banner
    /// sized with `tput cols` is sized for the pane. Until they open, a pane
    /// draws its ground and nothing else.
    pub fn expect_terminals(&self, ctx: &mut ViewContext<Self>) {
        self.terminals.update(ctx, |model, _| model.expect());
        // The panes draw differently from now on, and a frame already built
        // would otherwise be laid out again as it was.
        ctx.notify();
    }

    /// Whether shells are coming and have not been started yet.
    pub fn terminals_expected(&self, app: &AppContext) -> bool {
        self.terminals.as_ref(app).is_expected()
    }

    /// Whether a pane's shell is coming: every pane's, before
    /// [`Self::start_terminals`], and afterwards a pane's whose shell is still
    /// being opened behind the active tab's. See
    /// [`TerminalModel::is_opening`].
    pub fn terminal_coming(&self, pane: PaneId, app: &AppContext) -> bool {
        let terminals = self.terminals.as_ref(app);
        terminals.is_expected() || terminals.is_opening(pane)
    }

    /// Where a pane with no terminal writes the grid it measured, for the
    /// shell that opens in it later.
    pub(super) fn pane_measure(&self, app: &AppContext) -> crate::terminal_model::Measured {
        self.terminals.as_ref(app).measured()
    }

    /// Opens a shell in every pane, and in every pane opened from now on.
    ///
    /// Call once, after the window exists — and after its first frame, which
    /// is what measures the panes the shells open in; see
    /// [`Self::expect_terminals`]. Separate from [`Self::new`] for the reason
    /// the poll chains are separate from it: a headless snapshot and a test
    /// render this very view tree, and neither should leave a shell running
    /// to do it.
    pub fn start_terminals(&self, ctx: &mut ViewContext<Self>) {
        // The frame measured the active tab's panes; the tabs behind it are
        // worked out from what it measured, before their shells open.
        self.estimate_unmeasured_panes(ctx);
        // The active tab's shells here, for the frame after this one to draw,
        // and the rest off this thread behind them: forking sixty in place
        // held the window for most of a second. See `TerminalModel::start`.
        let active = self.active_pane_ids();
        let (shown, behind): (Vec<_>, Vec<_>) = self
            .open_panes()
            .into_iter()
            .partition(|(pane, _)| active.contains(pane));
        self.terminals
            .update(ctx, |model, ctx| model.start(&shown, &behind, ctx));
    }

    /// Ends the shell in every pane, for a window whose event loop is
    /// stopping, and hands back what to wait on before the process ends.
    ///
    /// The panes stay in the strip, which is what the session file brings
    /// back, and no shell opens in them again. Asked by the window's delegate
    /// rather than here because the window manager's close and macOS's Quit
    /// never reach the workspace — see [`TerminalModel::close_all`].
    pub fn end_terminals(&self, ctx: &mut ViewContext<Self>) -> Endings {
        self.terminals.update(ctx, |model, _| model.close_all())
    }

    /// Says whether shells opened from now on report command boundaries.
    ///
    /// Call before [`Self::start_terminals`]. Off is not a broken state — it
    /// is what a shell Crook has no integration for already does — and it is
    /// what a test asks for when it wants the whole session in one open block
    /// so that a drag across the output has something to select.
    #[cfg(test)]
    pub fn set_shell_marks(&self, enabled: bool, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.set_shell_marks(enabled));
    }

    /// Says whether shells opened from now on are login shells.
    ///
    /// Normally the setting decides, and it is applied when the window is
    /// built. This is the seam a test uses to stand a shell up in a world it
    /// controls: a login shell reads the startup files of whoever is running
    /// the suite, and a test whose result depends on what a developer's
    /// `~/.zprofile` prints is not a test.
    #[cfg(test)]
    pub fn set_shell_login(&self, login: bool, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.set_shell_login(login));
    }

    /// Whether the next shell opened will be a login shell.
    #[cfg(test)]
    pub fn shell_login(&self, app: &AppContext) -> bool {
        self.terminals.as_ref(app).shell_login()
    }

    /// Says which shell the panes run, or `None` for the user's own.
    ///
    /// Call before [`Self::start_terminals`], for the reason the two above
    /// are: a shell that is already running is the shell it is.
    pub fn set_shell(&self, shell: Option<PathBuf>, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.set_shell(shell));
    }

    /// Says what shells opened from now on are given in their environment,
    /// over everything else they are given. For tests: a shell started in the
    /// home of whoever runs the suite reads their rc files, and one of those
    /// that binds `ctrl-r` to a picker of its own turns a test of the shell's
    /// history search into a test of their configuration. See
    /// [`TerminalModel::set_environment`].
    #[cfg(test)]
    pub fn set_shell_environment(
        &self,
        environment: Vec<(String, String)>,
        ctx: &mut ViewContext<Self>,
    ) {
        self.terminals
            .update(ctx, |model, _| model.set_environment(environment));
    }

    /// Makes every shell opened from now on take `cost` longer to spawn. For
    /// tests: see [`TerminalModel::set_spawn_cost`].
    #[cfg(test)]
    pub fn set_shell_spawn_cost(&self, cost: Duration, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.set_spawn_cost(cost));
    }

    /// Says where this window answers questions, for every shell opened from
    /// now on to be told in `CROOK_SOCKET`. See [`crate::control`].
    ///
    /// Call before [`Self::start_terminals`], for the same reason again.
    pub fn set_control_socket(&self, socket: Option<PathBuf>, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.set_control_socket(socket));
    }

    /// The shell the next pane runs and whether it gets the marks, read the
    /// way the launch reads them, and whether the shell was named rather
    /// than resolved. What the Shell page prints: a page that said "zsh"
    /// while `--shell` had every pane running `/bin/sh` would be worse than
    /// no page.
    pub fn shell_standing(&self, app: &AppContext) -> (Standing, bool) {
        let terminals = self.terminals.as_ref(app);
        (
            Standing::of(terminals.shell(), crate::shell_integration::opted_out()),
            terminals.shell_is_named(),
        )
    }

    /// Writes to a pane's shell directly, going round the input field.
    ///
    /// **Not the path a command takes.** A person's line is composed in the
    /// field and sent by Enter — see [`Self::type_into_input`] and the element
    /// that owns it — and `--run` types it exactly that way, keystroke by
    /// keystroke. This is the raw write underneath, and it exists for the tests
    /// that have to put a shell in a state the field cannot ask for: an escape
    /// that takes the alt screen, a command that has to be running already.
    #[cfg(any(test, doc))]
    pub fn type_into(&self, pane: PaneId, text: &str, ctx: &mut ViewContext<Self>) {
        self.terminals
            .update(ctx, |model, _| model.type_into(pane, text));
    }

    /// Starts the caret blink. Call once, after the window exists.
    ///
    /// A chain rather than a timer, for the reason the poll chains are one: the
    /// next round is started by the previous one finishing, so there is exactly
    /// one wait outstanding and nothing to cancel. It is one of the things in
    /// the process that park a background worker — see
    /// [`crate::PARKED_WORKERS`] for the list — and, like the others, it is
    /// deliberately not started by a test or by the headless snapshot, both of
    /// which want a frame rather than a heartbeat.
    pub fn start_caret_blink(&mut self, ctx: &mut ViewContext<Self>) {
        self.carets_blink = true;
        self.start_blinking(ctx);
    }

    /// Starts the blink chain, unless it is already running, the window has
    /// not asked for one, or the window keeps still.
    fn start_blinking(&mut self, ctx: &mut ViewContext<Self>) {
        if !self.carets_blink || self.blinking || self.motion_is_reduced() {
            return;
        }
        self.blinking = true;
        self.blink_caret(ctx);
    }

    /// Waits out one half of the blink and repaints if a caret is on screen,
    /// for as long as the window does not keep still.
    fn blink_caret(&self, ctx: &mut ViewContext<Self>) {
        let waiting = ctx
            .background()
            .spawn(async { std::thread::sleep(CARET_PHASE) });

        ctx.spawn(waiting, |workspace, (), ctx| {
            // Asked to keep still: no timer at all, rather than one that
            // wakes twice a second to repaint nothing. Motion allowed again
            // starts the chain afresh — see `apply_motion`.
            if workspace.motion_is_reduced() {
                workspace.blinking = false;
                return;
            }
            if workspace.blink_repaints(ctx) {
                ctx.notify();
            }
            workspace.blink_caret(ctx);
        })
        .detach();
    }

    /// Whether this tick of the blink repaints the window, as it decides it.
    ///
    /// Only when something would actually be drawn differently. A window
    /// whose focused pane is running vim has no caret of its own, and
    /// repainting it twice a second for nobody is exactly the kind of idle
    /// tick the rest of this application does not have.
    ///
    /// And once more after a caret stops blinking — at rest, or the keys
    /// gone somewhere with none — because the frame the last tick drew may
    /// have been its dark half, and with nothing else to repaint the window
    /// a caret at rest would rest out of sight.
    pub(super) fn blink_repaints(&mut self, app: &AppContext) -> bool {
        let blinking = self.shows_a_caret(app);
        let settling = std::mem::replace(&mut self.caret_settling, blinking);
        blinking || settling
    }

    /// Whether any field on screen is drawing a caret that blinks.
    pub(super) fn shows_a_caret(&self, app: &AppContext) -> bool {
        // Every caret is solid while the window keeps still, and so is one
        // left alone for long enough: none of them blinks, whichever field
        // it is in. See `text_input::a_caret_blinks`.
        if !crate::text_input::a_caret_blinks() {
            return false;
        }
        // Nothing blinks in a window behind another. Nothing in it draws a
        // caret at all — not a pane's composer, see `body::contents`, nor a
        // field with the keys, see `TextField::with_window_focused` — and
        // repainting twice a second for a caret nobody draws is the idle tick
        // the window does not keep.
        if !self.window_focused {
            return false;
        }
        if self.a_popup_is_open() {
            // Except a plugin's own field inside the menu that is up, which is
            // the one caret a popup can carry. Asked of the host rather than
            // named, because there are two of them now — a branch being
            // invented and a tab being renamed — and neither is this struct's.
            return self.host.a_field_has_keys();
        }
        if self.changes_takes_keys() {
            return true;
        }
        let Some(pane) = self.tabs.focused_pane_id() else {
            return false;
        };
        // The settings page's search box is the other field that blinks, and
        // it is the one field that is not a pane's — so it is asked about
        // separately, in the one state it can have the keyboard in.
        if self
            .fields
            .borrow()
            .iter()
            .any(|(_, _, input)| input.has_keys())
        {
            return true;
        }
        self.terminal(pane, app).is_some_and(|(_, snapshot)| {
            pane_surface::of(&snapshot, std::time::Instant::now()).composer
        })
    }

    /// The divider drag in progress anywhere in the window.
    ///
    /// One for the window rather than one per divider, which is what makes
    /// "only one divider can be dragged at a time" a fact rather than a rule.
    pub(super) fn divider_drag(&self) -> &DividerDrag {
        &self.divider_drag
    }

    /// Where the caret of the field with the keyboard was last painted.
    ///
    /// What the window puts an input method's candidate list beside. With no
    /// composer drawn — a program that has taken the keyboard, vim or Claude
    /// Code — that is the program's cursor, or the place in a composition
    /// drawn over it that the input method's caret is at: the composer's caret
    /// is still where the prompt was when the program started, and a list
    /// beside it is a list nowhere near the word it is for. See
    /// [`PaneComposition`].
    ///
    /// `None` when nothing has the keyboard — the settings page is the
    /// focused pane — and when the caret has been scrolled out of view. And
    /// `None` while a one-line field has it — the tab search box, a find bar,
    /// a plugin's field — which takes an input method's commit and reports no
    /// caret, so the window leaves the list where it last put it.
    pub fn caret_rect(&self) -> Option<RectF> {
        let pane = self.tabs.focused_pane_id()?;
        if let Some(composition) = self
            .interactions
            .get(&pane)
            .map(|interaction| &interaction.composition)
            .filter(|composition| composition.is_listening())
        {
            return composition.caret_rect();
        }
        let input = self.inputs.get(&pane)?;
        input.has_keys().then(|| input.caret_rect()).flatten()
    }

    /// The command line being composed in a pane.
    /// Types `line` into the focused pane's composer and answers a completion
    /// about it with `answer`, as a shell would have: a picture's, so that the
    /// completion list can be drawn without a shell to ask. The text after
    /// the line's last `|`, if it has one, is typed after the answer, which is
    /// how a list filtered by typing is drawn.
    pub fn seed_completion(&mut self, line: &str, answer: &str, ctx: &mut ViewContext<Self>) {
        let Some(input) = self
            .tabs()
            .focused_pane_id()
            .and_then(|pane| self.inputs.get(&pane))
        else {
            log::warn!("no focused composer to seed a completion in");
            return;
        };
        let (asked, typed) = line.split_once('|').unwrap_or((line, ""));
        input.edit(|editor| editor.insert(asked));
        let serial = input.ask_for_completions();
        input.take_completions(serial, crate::completion::parse_answer(answer));
        input.edit(|editor| editor.insert(typed));
        ctx.notify();
    }

    /// Types `line` into the focused composer and puts the history list up
    /// over it, as Ctrl-R would: for `--history-fixture`.
    pub fn seed_history_list(&mut self, line: &str, ctx: &mut ViewContext<Self>) {
        let Some(input) = self
            .tabs()
            .focused_pane_id()
            .and_then(|pane| self.inputs.get(&pane))
        else {
            log::warn!("no focused composer to put the history list over");
            return;
        };
        // The shell's own history file is somebody's, and differs on every
        // machine: the fixture's records are the whole history.
        input.edit(|editor| {
            editor.seed_history(Vec::new());
            editor.insert(line);
        });
        if !input.offer_history() {
            log::warn!("nothing in the history fixture matches {line:?}");
        }
        ctx.notify();
    }

    pub(crate) fn input(&self, pane: PaneId) -> Option<&TextInput> {
        self.inputs.get(&pane)
    }

    /// Where a pane's block list is scrolled to, and what the pointer is over.
    pub(super) fn pane_blocks(&self, pane: PaneId) -> Option<&PaneBlocks> {
        self.interactions.get(&pane).map(|state| &state.blocks)
    }

    /// Scrolls a pane's block list by `lines`, positive being further down,
    /// and reports whether anything moved.
    ///
    /// For `--scroll-blocks`: a list scrolled off its own bottom is what draws
    /// the rule above the composer, and no unattended run can turn a wheel.
    pub fn scroll_blocks(&self, pane: PaneId, lines: f32, ctx: &mut ViewContext<Self>) -> bool {
        let Some(view) = self.pane_blocks(pane) else {
            return false;
        };
        let moved = view.apply(crate::pane_blocks::ScrollCause::Wheel(lines));
        ctx.notify();
        moved
    }

    /// Puts the pointer over one finished block, so that its copy control is
    /// drawn, and reports whether there was a block at that index.
    ///
    /// For `--hover-block`, and for the same reason: a hover only exists while
    /// somebody is holding a pointer still.
    pub fn hover_block(&self, pane: PaneId, index: usize, ctx: &mut ViewContext<Self>) -> bool {
        let (Some(view), Some(history)) = (self.pane_blocks(pane), self.terminal_blocks(pane, ctx))
        else {
            return false;
        };
        let Some(block) = history.get(index) else {
            return false;
        };
        view.hover(Some(block.id), None);
        ctx.notify();
        true
    }

    /// Opens the menu on one finished block by its index, reporting whether
    /// there was a block at that index.
    ///
    /// For `--block-menu`, and for a test: everywhere else a menu is opened by
    /// pressing the dots on a block, which names the block by its id.
    pub fn open_block_menu_at(
        &mut self,
        pane: PaneId,
        index: usize,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let Some(history) = self.terminal_blocks(pane, ctx) else {
            return false;
        };
        let Some(block) = history.get(index).map(|block| block.id) else {
            return false;
        };
        self.open_block_menu(pane, block, ctx);
        self.block_menu.is_open()
    }

    /// How many snapshots of a pane's grid have been built, for a test
    /// counting the ones a pane nobody can see does not build. `None` for a
    /// pane with no shell.
    #[cfg(test)]
    pub(super) fn snapshots_built(&self, pane: PaneId, app: &AppContext) -> Option<u64> {
        Some(self.terminals.as_ref(app).handle(pane)?.snapshots_built())
    }

    /// The commands that have finished in a pane, oldest first.
    pub(crate) fn terminal_blocks(
        &self,
        pane: PaneId,
        app: &AppContext,
    ) -> Option<Arc<BlockHistory>> {
        self.terminals.as_ref(app).blocks(pane)
    }

    /// The grid a pane is showing and the commands that have finished in it,
    /// for a caller that needs the two to agree: see
    /// [`TerminalHandle::snapshot_with_blocks`] for why they are read in that
    /// order.
    pub(crate) fn terminal_with_blocks(
        &self,
        pane: PaneId,
        app: &AppContext,
    ) -> Option<(Arc<Snapshot>, Arc<BlockHistory>)> {
        Some(
            self.terminals
                .as_ref(app)
                .handle(pane)?
                .snapshot_with_blocks(),
        )
    }

    /// The system clipboard every field copies to and pastes from.
    pub(crate) fn clipboard(&self) -> &Clipboard {
        &self.clipboard
    }

    /// Types into a pane's field without sending it, as if a person had.
    ///
    /// The other half of [`Self::type_into`], and the one the command line's
    /// `--type` uses: this leaves the text in the field for a picture to be
    /// taken of, where `--run` sends it to the shell.
    pub fn type_into_input(&self, pane: PaneId, text: &str, ctx: &mut ViewContext<Self>) {
        let Some(input) = self.inputs.get(&pane) else {
            log::warn!("nothing to type into: pane {pane:?} has no field");
            return;
        };
        input.edit(|editor| editor.insert(text));
        ctx.notify();
    }

    /// Types the paths of files dropped on the window into the focused pane,
    /// and says whether they went anywhere.
    ///
    /// Into its composer at the caret when it is showing one, quoted for the
    /// shell that will run the line, as a paste into the field would be.
    /// Otherwise to the pty instead, the way the paste chord sends the
    /// clipboard there: bracketed when the program reading it asked for
    /// that, which is how an agent tells a pasted path from a typed one, and
    /// with the block list brought back to the live block, as any key sent
    /// there brings it. Quoting and what is left out are
    /// [`file_drop::line`]'s.
    ///
    /// **Quoted for whoever reads it**, which is not always a program when
    /// there is no composer. With no command running and no full-screen
    /// program up, the reader is the pane's shell at its prompt: a shell
    /// with no marks, say, whose one open block has outgrown the screen and
    /// taken the composer with it — cmd.exe's and PowerShell's after their
    /// first screenful. Only a command the shell said is running, or the
    /// alternate screen, is a program.
    ///
    /// Which leaves a program under a shell with no marks reading what was
    /// spelled for the shell, in the composer or out of it: such a shell
    /// never says a command is running, so on the main screen nothing tells
    /// it apart from what it started — `wsl`, `ssh`, a nested shell, an
    /// agent. Off cmd.exe and PowerShell the two spellings are one and the
    /// same. For those two, [`file_drop::line`] leaves out a name that a
    /// shell started from them could run part of, and a program under
    /// PowerShell may not undo the quotes its spelling doubles.
    ///
    /// **The focused pane, not the one under the pointer.** A drop says
    /// nothing about where it landed — see [`Event::FilesDropped`] — and the
    /// pointer's last position is from before the drag began, wherever it
    /// left the window. So it goes where a paste would, and on the same
    /// terms: only while that pane has the keyboard and is on screen. A
    /// menu, a question, a find bar or another field holding the keyboard
    /// keeps the drop out of the pane beneath, as it keeps the paste chord
    /// out, and so does a section of the sidebar showing in place of the
    /// panes: the pane's field still holds the keyboard then, but nothing
    /// typed reaches a pane that is not drawn.
    ///
    /// Nor in the second the keys are held after an agent's card went down:
    /// the pane is as often as not that agent's, with its permission dialog
    /// up, and a paste is typing it did not ask for. See
    /// [`Self::hold_the_keys`].
    ///
    /// [`Event::FilesDropped`]: crookui_core::event::Event::FilesDropped
    pub fn drop_files(&mut self, paths: &[PathBuf], ctx: &mut ViewContext<Self>) -> bool {
        let Some(pane) = self.tabs.focused_pane_id() else {
            return false;
        };
        if !self.pane_takes_keys(pane) || !self.pane_is_on_screen(pane) || self.keys_are_held() {
            return false;
        }
        let Some((handle, snapshot)) = self.terminal(pane, ctx) else {
            return false;
        };
        let shell = self
            .terminals
            .as_ref(ctx)
            .shell_of(pane)
            .map(Path::to_path_buf);
        let surface = pane_surface::of(&snapshot, Instant::now());

        if surface.composer {
            let (Some(line), Some(input)) = (
                file_drop::line(paths, shell.as_deref()),
                self.inputs.get(&pane),
            ) else {
                return false;
            };
            input.edit(|editor| editor.paste(&line));
            ctx.notify();
            return true;
        }

        let a_program_reads = snapshot.alt_screen || snapshot.live_block.state.is_running();
        let reader = shell.as_deref().filter(|_| !a_program_reads);
        let Some(line) = file_drop::line(paths, reader) else {
            return false;
        };
        if !handle.paste(&line) {
            return false;
        }
        if surface.surface == Surface::Blocks
            && let Some(view) = self.pane_blocks(pane)
        {
            view.apply(ScrollCause::KeyToPty);
        }
        ctx.notify();
        true
    }

    /// Selects the first occurrence of `text` in a pane's field, reporting
    /// whether it was there to select.
    ///
    /// For `--select`: a selection is a state nobody can be dragging out while
    /// a headless frame is being rendered.
    pub fn select_in_input(&self, pane: PaneId, text: &str, ctx: &mut ViewContext<Self>) -> bool {
        let Some(input) = self.inputs.get(&pane) else {
            return false;
        };

        let found = input.edit(|editor| {
            let Some(at) = editor.text().find(text) else {
                return false;
            };
            editor.set_selection(Selection::new(at, at + text.len()));
            true
        });
        ctx.notify();
        found
    }

    /// What a pane's shell is showing, for a caller that wants the text rather
    /// than the pixels.
    pub fn terminal_text(&self, pane: PaneId, app: &AppContext) -> Option<String> {
        Some(self.terminals.as_ref(app).snapshot(pane)?.text())
    }

    /// What is selected in a pane's output, or `None` when nothing is.
    ///
    /// Resolved against the blocks rather than read out of the emulator: a
    /// selection names a block and a row of it, and all but the newest of
    /// those left the grid when their commands ended.
    ///
    /// Against the space the gesture was made in rather than the surface the
    /// pane is showing now. The two are the same for as long as a selection
    /// lives — a pane that changes surface lets go of it — and asking the
    /// selection is what makes that a fact rather than a hope.
    ///
    /// Without the rows the find bar's filter hides, as the copy chord takes
    /// it: see [`Output::selected_text`](super::Output::selected_text).
    #[cfg(test)]
    pub fn terminal_selection(&self, pane: PaneId, app: &AppContext) -> Option<String> {
        let interaction = self.interaction(pane)?;
        let selection = interaction.selection.selection()?;
        let model = self.terminals.as_ref(app);
        let snapshot = model.snapshot(pane)?;

        if interaction.selection.cells() == Cells::Grid {
            let handle = model.handle(pane)?;
            let slack = snapshot.rows;
            let (first, last) = (
                selection
                    .anchor
                    .row
                    .min(selection.head.row)
                    .saturating_sub(slack),
                selection.anchor.row.max(selection.head.row) + slack,
            );
            let (rows, at) = handle.harvest_rows(first, last);
            return selection.text(&Blocks::one(
                selection.anchor.block,
                Rows::Stored(&rows),
                at,
            ));
        }
        let blocks = model.blocks(pane)?;
        let filtered = self.filtered_rows(pane, app);
        selection.text_with(
            &Blocks::list(&blocks, &snapshot),
            as_filter(filtered.as_ref()),
        )
    }

    /// Selects the first occurrence of `text` in a pane's output, reporting
    /// whether the screen was showing it.
    ///
    /// The output's half of [`Self::select_in_input`], and it exists for the
    /// same reason: a selection is a state somebody is holding a button down
    /// to be in, and nobody is holding anything down in a headless run. See
    /// `--select-output`.
    #[cfg(test)]
    pub fn select_in_output(&self, pane: PaneId, text: &str, ctx: &mut ViewContext<Self>) -> bool {
        self.select_in_output_through(pane, text, text, ctx)
    }

    /// Selects from the first occurrence of `from` to the first occurrence of
    /// `to`, reporting whether the output was showing both.
    ///
    /// Two markers because one string cannot name a region that crosses a
    /// block boundary without spelling out the prompt between them, and a
    /// prompt is whatever `PS1` was. See `--select-through`.
    pub fn select_in_output_through(
        &self,
        pane: PaneId,
        from: &str,
        to: &str,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let Some((snapshot, blocks)) = self.terminal_with_blocks(pane, ctx) else {
            return false;
        };
        let cells = if Self::grid_surface(&snapshot) {
            Cells::Grid
        } else {
            Cells::List
        };
        let addressed = match cells {
            Cells::Grid => Blocks::grid(&snapshot, snapshot.live_block.id),
            Cells::List => Blocks::list(&blocks, &snapshot),
        };
        let Some(found) = addressed.find_through(from, to) else {
            return false;
        };
        let Some(interaction) = self.interaction(pane) else {
            return false;
        };

        interaction.selection.select(found, snapshot.columns, cells);
        ctx.notify();
        true
    }

    /// Lets go of what is selected in a pane's output.
    ///
    /// Dispatched by the grid rather than done where it is decided, and
    /// [`WorkspaceAction::ReleaseSelection`] says why: the grid and the field
    /// under it route one keystroke against one answer, and this is what runs
    /// after both of them have had it.
    fn release_selection(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(interaction) = self.interaction(pane) else {
            return;
        };
        if interaction.selection.clear() {
            ctx.notify();
        }
    }

    /// Pastes PRIMARY into a pane, for a middle press on it that its program
    /// did not take.
    ///
    /// Read on the pool, and pasted when the answer comes home: PRIMARY
    /// belongs to whichever program last selected something, and reading it
    /// waits on that program — for seconds, for one that never answers. See
    /// [`crate::clipboard`].
    ///
    /// The pane is focused first, as a click on it focuses it. The text is
    /// about to land there, and the Enter that runs it has to as well — not
    /// in the pane the keyboard happened to be in.
    ///
    /// **One read at a time.** A read holds a worker of the pool for as long
    /// as PRIMARY's owner takes, and one that has stopped answering takes
    /// about half a minute; the pool is a handful of workers shared with the
    /// terminals' timers and the plugins, so a read per press would let a few
    /// impatient clicks stall all of them. A press that arrives while a read
    /// is out joins it instead: the answer goes to the pane pressed last,
    /// which is the one now focused.
    ///
    /// **Unless a selection here has taken PRIMARY since.** A read is put to
    /// whoever held PRIMARY when it began, so the one out then is asking a
    /// program that holds it no more — one that may never answer — about a
    /// selection that is not the latest. The press reads again instead, and
    /// Crook answers that read at once from what it holds. The old read's
    /// answer, whenever it comes, is dropped: whoever pressed for it has
    /// selected something newer since. See [`crate::clipboard::primary_taken`].
    ///
    /// And none at all while the keys are held after an agent's card went
    /// down, as a paste by the chord is held — see [`Self::paste_into`].
    fn paste_primary(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        if self.keys_are_held() {
            return;
        }
        self.handle_action(&WorkspaceAction::Tab(TabAction::FocusPane(pane)), ctx);
        let taken = crate::clipboard::primary_taken();
        if let Some(paste) = self
            .primary_paste
            .as_mut()
            .filter(|paste| paste.taken == taken)
        {
            paste.pane = pane;
            return;
        }
        let Some(read) = self.clipboard.read_primary() else {
            return;
        };
        self.primary_paste = Some(PrimaryPaste { pane, taken });
        let reading = ctx.background().spawn(async move { read() });
        ctx.spawn(reading, move |workspace, text, ctx| {
            // Its own place only, if it still has one: a read begun since,
            // after a selection here, holds it now and is the one waited on.
            let Some(paste) = workspace
                .primary_paste
                .take_if(|paste| paste.taken == taken)
            else {
                return;
            };
            // And nothing, even so, once a selection here has taken PRIMARY:
            // the answer is what was selected before, which a press now would
            // not paste.
            if taken != crate::clipboard::primary_taken() {
                return;
            }
            if let Some(text) = text.filter(|text| !text.is_empty()) {
                workspace.paste_into(paste.pane, &text, ctx);
            }
        })
        .detach();
    }

    /// Puts pasted text where typing in `pane` would go, as of now.
    ///
    /// Asked when the text arrives rather than when the press did, because a
    /// read of PRIMARY takes as long as its owner takes and the pane does not
    /// wait: a command that started in between has taken the composer away,
    /// and the text belongs to the program. The composer gets it at its caret,
    /// added to the line rather than put over what is selected in it — see
    /// [`TextInput::paste_primary`]; the pty gets it through
    /// [`TerminalHandle::paste`], bracketed when the program asked.
    ///
    /// Nowhere while the keys are held after an agent's card went down —
    /// see [`Self::hold_the_keys`] — since the read may come back inside the
    /// second after the press: the pane may be that agent's, with its
    /// permission dialog up, and a paste is typing too.
    fn paste_into(&mut self, pane: PaneId, text: &str, ctx: &mut ViewContext<Self>) {
        if self.keys_are_held() {
            return;
        }
        let Some((handle, snapshot)) = self.terminal(pane, ctx) else {
            return;
        };
        if pane_surface::of(&snapshot, Instant::now()).composer {
            if let Some(input) = self.inputs.get(&pane) {
                input.paste_primary(text);
                ctx.notify();
            }
            return;
        }
        if !handle.paste(text) {
            log::debug!("nothing was pasted into the shell");
            return;
        }
        // What typing does to a list scrolled back through: the text went to
        // the live block, and that is where the person is now looking.
        if let Some(view) = self.pane_blocks(pane) {
            view.apply(ScrollCause::KeyToPty);
        }
        // And a frame whatever the surface: the paste scrolled the grid to the
        // live output, which no frame has drawn yet, and a program that does
        // not echo — a password prompt — prints nothing that would ask for
        // one. The keyboard's paste asks for the same frame, on `SentToPty`.
        ctx.notify();
    }

    /// Whether a pane showing `snapshot` draws one grid rather than a list of
    /// blocks, which is the one thing a selection is resolved differently for.
    fn grid_surface(snapshot: &Snapshot) -> bool {
        pane_surface::of(snapshot, std::time::Instant::now()).surface == pane_surface::Surface::Grid
    }

    /// Starts the git gather chain. Call once, after the window exists.
    ///
    /// Separate from [`Self::new`] for the reason the shells are: a headless
    /// snapshot and a test render the real view tree without ever spawning a
    /// subprocess or parking a worker thread.
    pub fn start_git_poll(&self, ctx: &mut ViewContext<Self>) {
        let wants_diff = wants_diff_stats(self.options);
        self.git.update(ctx, |model, ctx| {
            model.set_diff_stats_wanted(wants_diff);
            model.start(ctx);
        });
    }

    /// Renames a tab, or takes the rename back.
    ///
    /// `None` puts back the name the tab was opened with, which is where a
    /// rename to an empty field lands: somebody who clears the box is asking
    /// for the name they had before they touched it, not for a row with no
    /// name.
    ///
    /// One of the tab services a plugin has and the strip's own `Copy` action
    /// vocabulary cannot carry — a `TabAction` holds no `String` — so it is a
    /// call rather than an action, the way `update_session` is for the other
    /// half of the same gesture.
    ///
    /// Saved at once, because a name somebody typed is what the session file
    /// is for and nothing else is certain to come along and save it: a
    /// rename followed by quitting came back under the old name.
    pub fn rename_tab(&mut self, id: TabId, name: Option<String>, ctx: &mut ViewContext<Self>) {
        let Some(tab) = self.tabs.get_mut(id) else {
            return;
        };
        tab.set_name(name);
        self.save_session(ctx);
        ctx.notify();
    }

    /// Renames a pane, or takes the rename back, and saves it — the pane's
    /// half of [`rename_tab`](Self::rename_tab).
    ///
    /// Not [`update_session`](Self::update_session) and a save after it at
    /// every call: that is how an agent's progress reaches a pane, many
    /// times a second, and a name is the one thing in there a person typed.
    pub fn rename_pane(&mut self, id: PaneId, name: Option<String>, ctx: &mut ViewContext<Self>) {
        if self.update_session(id, ctx, |session| session.custom_title = name) {
            self.save_session(ctx);
        }
    }

    /// Reports the agent's progress into one session, and repaints the chip
    /// that shows it. Returns whether the pane is still open.
    ///
    /// A closure rather than a returned `&mut AgentSession`, because the
    /// repaint has to be part of the same call: a caller that renamed a
    /// session and did not notify would leave the old title on screen with
    /// nothing reporting an error, until some unrelated click happened to
    /// rebuild the frame.
    ///
    /// Addressed by [`PaneId`], because a session belongs to a pane. Taking a
    /// [`TabId`] would mean writing into whichever pane of that tab happens to
    /// be focused when the agent reports — a race between a person clicking
    /// and a background task finishing.
    ///
    /// **A report that changed nothing asks for no frame**, and follows
    /// nothing either: it returns before the git lookup, the Changes column
    /// and the notify, every one of which is about a session that moved. A
    /// working agent sends a great many of them. Claude Code turns the glyph
    /// in front of its title about once a second while it works, in a tab
    /// that never had the keyboard — one `crook tab new` opened — and each
    /// turn is the same name and the same running; its hooks say running
    /// again around every tool it calls. Each was a rebuild of the whole
    /// window of its own, for a row that looked exactly as it did. What
    /// counts as a change is [`AgentSession::says_the_same_as`]'s to say.
    ///
    /// The report's own rebuild is all that goes. Both reports come only
    /// while an agent runs, and while one runs `Self::keep_breathing`
    /// redraws the window every breath for as long as the tab list is
    /// showing; the window goes quiet for an agent at work behind it only
    /// with the list hidden or a settings page up.
    pub fn update_session(
        &mut self,
        id: PaneId,
        ctx: &mut ViewContext<Self>,
        report: impl FnOnce(&mut AgentSession),
    ) -> bool {
        let Some(pane) = self.tabs.pane_mut(id) else {
            return false;
        };

        let before = pane.session().clone();
        report(pane.session_mut());
        if pane.session().says_the_same_as(&before) {
            return true;
        }
        let was_working = super::finish::at_work(&before).is_some();
        let stopped = was_working && super::finish::at_work(pane.session()).is_none();
        // A report can move the session somewhere else, and the git facts a
        // row shows are looked up by directory — which is what makes the branch
        // chip follow a shell's `cd`. The Changes column follows it into
        // another repository the same way.
        self.sync_git(ctx);
        // And a `cd` out of a checkout this window locked may have been the
        // last pane in it leaving.
        self.release_vacated(ctx);
        self.follow_changes(ctx);
        // What an agent or a command leaves behind when it stops is what a
        // question about finishing its checkout has to show.
        if stopped {
            self.look_again_after(id, ctx);
        }
        ctx.notify();
        true
    }

    /// Mutes `panes`, or lets them call again: see [`AgentSession::muted`].
    ///
    /// Saved at once, as a pin is: it is a thing a person set on the row,
    /// and one they would have to set again after a crash otherwise.
    pub(crate) fn mute(&mut self, panes: &[PaneId], muted: bool, ctx: &mut ViewContext<Self>) {
        for pane in panes {
            self.update_session(*pane, ctx, |session| session.muted = muted);
        }
        self.save_session(ctx);
    }

    /// Records the pull request a pane's agent said its work is.
    ///
    /// Against the branch the pane is on *now*, and its repository, read from
    /// `HEAD` rather than from the git facts a row prints, which are up to a
    /// poll old — see [`PullRequest::branch`] — and read as the branch being
    /// rebased while a rebase has `HEAD` detached. The same address said again keeps what the
    /// last check found, since that answer is still about it; a new one
    /// starts unchecked.
    fn pull_request_reported(
        &mut self,
        pane: PaneId,
        url: String,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let branch = self
            .tabs
            .pane(pane)
            .and_then(|pane| pane.session().working_directory.as_deref())
            .and_then(crate::git::branch_at_work);
        self.update_session(pane, ctx, |session| match &mut session.pull_request {
            Some(known) if known.url == url => known.branch = branch,
            _ => session.pull_request = Some(PullRequest::new(url, branch)),
        })
    }

    /// Drops every pull request whose pane is no longer on the branch it was
    /// reported on.
    ///
    /// Asked of `HEAD` for exactly the panes that hold one — a few syscalls
    /// each, and usually none at all — whenever the git model says a branch
    /// or a count changed, and whenever a pane moves. Not on a clock: a branch
    /// switch is what the git model's own gather notices, and this rides on
    /// it. What counts as leaving is [`PullRequest::is_left_for`]'s: another
    /// branch, another repository or none — not a rebase, and not a detached
    /// `HEAD` in the same repository.
    fn forget_moved_pull_requests(&mut self, ctx: &mut ViewContext<Self>) {
        let moved: Vec<PaneId> = self
            .tabs
            .panes()
            .filter(|(_, pane)| {
                let session = pane.session();
                session.pull_request.as_ref().is_some_and(|pull_request| {
                    let now = session
                        .working_directory
                        .as_deref()
                        .and_then(crate::git::branch_at_work);
                    pull_request.is_left_for(now.as_ref())
                })
            })
            .map(|(_, pane)| pane.id())
            .collect();
        // Its own repaint, since a directory said again is a report that
        // changed nothing and repaints nothing, and the pull request that
        // goes may be another pane's.
        if !moved.is_empty() {
            ctx.notify();
        }
        for pane in moved {
            if let Some(pane) = self.tabs.pane_mut(pane) {
                pane.session_mut().pull_request = None;
            }
        }
    }

    /// Opens the pull request a pane's agent reported, in the browser.
    ///
    /// Through [`crate::browser`], and so through its allow-list as well as
    /// the wire's: an address that reached a session has already been held
    /// to https, and the second check costs nothing and keeps the one place
    /// that starts a browser the one place that decides what it may open.
    pub(crate) fn open_pull_request(&self, pane: PaneId) {
        let Some(pull_request) = self
            .tabs
            .pane(pane)
            .and_then(|pane| pane.session().pull_request.as_ref())
        else {
            return;
        };
        crate::browser::open(&pull_request.url);
    }

    /// Asks the person's own `gh` how a pane's pull request stands, once.
    ///
    /// The one place Crook asks the network about a pull request, and only
    /// on this press: see [`crate::forge`]. The answer lands on the session
    /// and the card shows it until the next press. A press while one is
    /// already asking does nothing — the menu draws the entry inert then —
    /// and an answer that comes home to a pull request that has since gone,
    /// or been replaced by another, is about nothing on screen and dropped.
    pub(crate) fn check_pull_request(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(pull_request) = self
            .tabs
            .pane(pane)
            .and_then(|pane| pane.session().pull_request.as_ref())
        else {
            return;
        };
        if pull_request.check == Some(PullRequestCheck::Asking) {
            return;
        }
        let url = pull_request.url.clone();
        self.update_session(pane, ctx, |session| {
            if let Some(pull_request) = &mut session.pull_request {
                pull_request.check = Some(PullRequestCheck::Asking);
            }
        });

        let gh = self.gh.clone();
        let asked = url.clone();
        let asking = ctx
            .background()
            .spawn(async move { crate::forge::check(&gh, &asked, crate::forge::TIMEOUT) });
        ctx.spawn(asking, move |workspace, answer, ctx| {
            workspace.update_session(pane, ctx, |session| {
                if let Some(pull_request) = &mut session.pull_request
                    && pull_request.url == url
                {
                    pull_request.check = Some(match answer {
                        Ok(found) => PullRequestCheck::Answered(found),
                        Err(error) => PullRequestCheck::Failed(error),
                    });
                }
            });
        })
        .detach();
    }

    /// Looks for the file a path under the pointer in `pane`'s output names,
    /// on the background pool, and underlines the path if it is still under
    /// the pointer and there is something there to open.
    ///
    /// The look is a `stat`, and on a network mount whose server has gone a
    /// `stat` blocks for as long as the mount does — so it is never done on
    /// this thread, and a pane has one look out at a time: see
    /// [`crate::pane_link`]. The next path the pointer found while one was
    /// out is looked for when that one comes home.
    ///
    /// Whether an editor is named is read here rather than on the pool, and
    /// decides with what was found whether the path is a link at all: a
    /// program goes to the editor or nowhere.
    fn look_for_path(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(path) = self
            .interactions
            .get(&pane)
            .and_then(|interaction| interaction.links.take_look())
        else {
            return;
        };
        let editor = (self.path_editor)().is_some();
        let look = self.look_for_file.clone();
        let looking = ctx.background().spawn(async move {
            let opens = Opens::of(look(&path), editor);
            (path, opens)
        });
        ctx.spawn(looking, move |workspace, (path, opens), ctx| {
            // A pane closed while its look was out has nothing to underline.
            let Some(links) = workspace
                .interactions
                .get(&pane)
                .map(|interaction| interaction.links.clone())
            else {
                return;
            };
            if links.found(&path, opens) {
                ctx.notify();
            }
            workspace.look_for_path(pane, ctx);
        })
        .detach();
    }

    /// Opens the file a chord-click on a path in `pane`'s output landed on:
    /// in the editor at the line it names, or with the platform's handler as
    /// a `file://` URL — whichever its look decided.
    ///
    /// Started from here and not waited for, as the Changes column starts its
    /// editor. A failure is logged and nothing else: the press has nowhere to
    /// say so, and an editor that would not start is the person's own.
    fn open_path(&mut self, pane: PaneId) {
        let Some((file, opens)) = self
            .interactions
            .get(&pane)
            .and_then(|interaction| interaction.links.take_pressed())
        else {
            return;
        };
        match opens {
            Opens::InEditor => {
                // Named when the file was looked for; a test that changed its
                // mind since is the only way to be without one now.
                let Some(editor) = (self.path_editor)() else {
                    return;
                };
                if let Err(error) = editor.open(&file.path, file.line.unwrap_or(1)) {
                    log::warn!(
                        "could not start {} on {}: {error}",
                        editor.name(),
                        file.path.display()
                    );
                }
            }
            Opens::ByPlatform => {
                crate::browser::open(&pane_link::file_url(&file.path));
            }
        }
    }

    /// Looks for the file a path names with `look` rather than
    /// [`Found::at`], for a test that has to see which thread asks, or has to
    /// hold the answer back.
    #[cfg(test)]
    pub(super) fn look_for_files_with(
        &mut self,
        look: impl Fn(&Path) -> Found + Send + Sync + 'static,
    ) {
        self.look_for_file = Arc::new(look);
    }

    /// Opens a path in `editor`'s answer rather than the one `$VISUAL` or
    /// `$EDITOR` names.
    #[cfg(test)]
    pub(super) fn open_paths_with(&mut self, editor: fn() -> Option<Editor>) {
        self.path_editor = editor;
    }

    /// Finds the checkout a directory is in with `find` rather than
    /// [`checkout_of`], for a test that has to see where the Changes column
    /// asks, or has to hold the answer back.
    #[cfg(test)]
    pub(super) fn find_checkouts_with(
        &mut self,
        find: impl Fn(PathBuf) -> PathBuf + Send + Sync + 'static,
    ) {
        self.find_checkout = Arc::new(find);
    }

    /// Points "Check pull request" at another program than the person's own
    /// `gh`, for a test that hands it a fake.
    #[cfg(test)]
    pub(crate) fn set_gh(&mut self, program: String) {
        self.gh = program;
    }

    /// Puts the login entry in place with `apply` rather than
    /// [`crate::login_item::apply`], for a test that says what the system
    /// answered.
    #[cfg(test)]
    pub(super) fn apply_login_items_with(&mut self, apply: fn(bool) -> Result<(), String>) {
        self.apply_login_item = apply;
    }

    /// How many answers to a press of Open at login the window has taken,
    /// for a test to wait on.
    #[cfg(test)]
    pub(super) fn login_items_answered(&self) -> u64 {
        self.login_items_answered
    }

    /// Records that a pane's shell rang the bell.
    ///
    /// A bell is a program saying "look at me", so it becomes the one status
    /// that means exactly that — and only in a pane nobody is looking at. The
    /// pane with the keyboard, in a window in front, is already being looked
    /// at, and a shell that rings on every ambiguous Tab completion would
    /// otherwise paint its own row amber while somebody typed in it.
    ///
    /// It is cleared by looking: [`Self::attend`] runs on every focus change,
    /// the window's included.
    ///
    /// Plugins watching for a bell are told about *every* one, including the
    /// looked-at pane's, because looking here means the keyboard and the
    /// window's focus and not a person's attention: a window left in front
    /// of an empty chair has its pane looked at the whole time nobody is
    /// there, and a bell suppressed on that ground would be the one bell that
    /// mattered. What the strip does with a bell and what a plugin does with
    /// one are different questions, and this is where they part.
    fn ring(&mut self, pane: PaneId, while_running: bool, ctx: &mut ViewContext<Self>) -> bool {
        self.bell_rang(pane, while_running, ctx);
        if self.general().audible_bell {
            self.sound_the_bell();
        }

        if self.looking_at() == Some(pane) {
            // Not "nothing to write into" — the pane is there and the bell was
            // heard. Reporting `true` is what keeps this out of the log line
            // that means a pane has gone.
            return true;
        }
        let was = self.notified_status(pane);
        let reported = self.update_session(pane, ctx, |session| {
            // A bell after a notification asks for the look the notification
            // already asked for, and says less: Claude Code's
            // `iterm2_with_bell` channel sends exactly that pair, and a bell
            // that took the notification's place would take its words too.
            // The first ring nobody has seen is the news. A program that
            // rings in a loop behind the window is not saying more each
            // time, and every later ring would otherwise be a change to the
            // session and a rebuild of the window for it.
            if session.attention.is_none() {
                session.touch(SystemTime::now());
            }
            if !matches!(session.attention, Some(Attention::Notification(_))) {
                session.attention = Some(Attention::Bell);
            }
        });
        self.tell_the_desktop(pane, was, ctx);
        self.keep_sorted(ctx);
        reported
    }

    /// Plays the system's alert sound, unless it played a moment ago.
    ///
    /// `terminal_model` already hands a burst of bells over as one per read;
    /// this is the same rule across reads and across panes, so that a loop
    /// printing `\a` in four panes is one sound every so often and not a
    /// buzz. Never from a test, whose sound would be the machine's.
    fn sound_the_bell(&mut self) {
        let now = Instant::now();
        if self
            .bell_sounded
            .is_some_and(|sounded| now.duration_since(sounded) < crate::bell::QUIET)
        {
            return;
        }
        self.bell_sounded = Some(now);
        #[cfg(test)]
        {
            self.bells_sounded += 1;
        }
        #[cfg(not(test))]
        crate::bell::sound();
    }

    /// How many times the bell has been sounded, for a test to count.
    #[cfg(test)]
    pub(crate) fn bells_sounded(&self) -> usize {
        self.bells_sounded
    }

    /// Records that a program in a pane sent one of the notifications other
    /// terminals show — OSC 9, 777 or 99.
    ///
    /// A bell with words: it asks for a look in a pane nobody is looking at,
    /// is cleared by looking, and says on the row what it was about. It is
    /// deliberately not a status. The program that sent it may be an agent
    /// that has said it is running, and still is; or one on a machine with
    /// no Crook binary, which has never said anything else, and whose row
    /// is drawn as waiting the way a bell's is.
    ///
    /// The title and the body go on the row's one line together, the way
    /// Claude Code joins them itself for OSC 9, which has room for only one.
    ///
    /// None is taken over a failure the agent said, for the reason a hook's
    /// `needs-input` is not ([`Self::failure_stands`]): with nothing run
    /// since, it is the same stop. Claude Code sends its idle reminder down
    /// its notification channel right after its Notification hook, so a
    /// person who set that channel to `ghostty` — as Crook tells one without
    /// the plugin to — would otherwise see "Claude Code: Claude is waiting
    /// for your input" on the row in place of what went wrong, and the
    /// failure they had already looked at asking for a look again.
    fn notified(
        &mut self,
        pane: PaneId,
        title: Option<&str>,
        body: Option<&str>,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        let message = match (title, body) {
            (Some(title), Some(body)) => format!("{title}: {body}"),
            (Some(text), None) | (None, Some(text)) => text.to_owned(),
            (None, None) => return self.tabs.pane(pane).is_some(),
        };
        if self.looking_at() == Some(pane) || self.agent_failed(pane) {
            return true;
        }
        let was = self.notified_status(pane);
        let reported = self.update_session(pane, ctx, |session| {
            session.attention = Some(Attention::Notification(message));
            session.touch(SystemTime::now());
        });
        self.tell_the_desktop(pane, was, ctx);
        self.keep_sorted(ctx);
        reported
    }

    /// Records what the program in a pane said it was doing — or, with a
    /// [`StatusSource::CommandEnded`], that the shell ended the command it was
    /// and took its status back to idle.
    ///
    /// The status is written as said, and the title beside it when one came:
    /// it is the agent's own name for its work, which is what
    /// `derived_title` has always been. The message is written as said too,
    /// and it is the one field a report *clears*: it is what a stopped agent
    /// is waiting for, or what stopped it, so it lives exactly as long as the
    /// `NeedsInput` or the `Failed` that brought it, and a title-only report
    /// cannot leave a stale question on the row. What is decided here is
    /// attention. A change in a pane without the keyboard is something that
    /// happened while nobody was looking, and it asks for a look — unless the
    /// change is to running, which is an agent getting on with it and the one
    /// change nobody needs to see. Running also *takes back* the attention
    /// a stop asked for, since the stop it announced is over. Nor does the
    /// idle a title says between a hook's reports
    /// ([`StatusSource::TitleBetweenHooks`]) ask for one, or post a desktop
    /// notice: it may be a permission dialog opening six seconds ahead of the
    /// notification that asks, and whatever the hooks say next is the change,
    /// an idle included, measured from the running that idle stood in for.
    ///
    /// One report is not taken at all: a hook's `needs-input` over a failure
    /// a hook said, with nothing run between. That is the same stop, seen
    /// again, and the failure says more about it — Claude Code's "Claude is
    /// waiting for your input", a minute after the turn an API error ended,
    /// would otherwise take "You've hit your limit · resets 5pm" off the row,
    /// answer a wait for a question nobody asked and leave a wait for idle
    /// to print a reminder in place of the error. See
    /// [`Self::failure_stands`].
    ///
    /// Every status a row shows is written here, whoever said it — a hook,
    /// the title's glyph, the shell ending a command — so this is also where
    /// the control socket's watches hear one, and a `crook pane wait` hears
    /// the title the way the row does. See [`Self::tell_watches_the_status`].
    #[expect(
        clippy::too_many_arguments,
        reason = "a report is its status, its title, its message and its session, each read apart"
    )]
    fn agent_reported(
        &mut self,
        pane: PaneId,
        status: AgentStatus,
        title: Option<String>,
        message: Option<String>,
        session: Option<&str>,
        source: StatusSource,
        ctx: &mut ViewContext<Self>,
    ) -> bool {
        if self.failure_stands(pane, status, source) {
            return true;
        }
        let between = |source| matches!(source, StatusSource::TitleBetweenHooks(_));
        let looking = self.looking_at() == Some(pane);
        let was = self.shown_before_a_report(pane);
        let said = self.said(pane);
        let reported = self.update_session(pane, ctx, |session| {
            if let Some(title) = title {
                session.derived_title = Some(title);
            }
            let changed = session.status != status || between(session.source);
            // A turn started, stopped, failed or asked, looked at or not:
            // the starting is the person's own word in the conversation,
            // and counts as the agent's does. Not the title's guesses
            // between two hooks, which are no report of either.
            if changed && !between(source) {
                session.touch(SystemTime::now());
            }
            session.status = status;
            session.source = source;
            session.message =
                message.filter(|_| matches!(status, AgentStatus::NeedsInput | AgentStatus::Failed));
            if status == AgentStatus::Running {
                session.attention = None;
            } else if changed && !looking && !between(source) {
                session.attention = Some(Attention::StatusChange);
            }
        });
        // The questions the report ends go before the desktop is told: a
        // failure said while one was up is the failure's notice, and the
        // row's question, mirrored still, would have stood in its place.
        // `was` is from before, when the question was the row's.
        self.end_asks_a_report_ends(pane, status, session, source);
        self.mirror_asks(ctx);
        if !between(source) {
            self.tell_the_desktop(pane, was, ctx);
            self.keep_sorted(ctx);
        }
        self.tell_watches_the_status(pane, said);
        if status == AgentStatus::Running {
            self.start_breathing(ctx);
        }
        self.tell_watches_the_asks();
        // The card says the question may have been answered in the agent's
        // tab, a line that pushes its buttons down: they wait again, so a
        // pointer on its way to one does not land on what moved under it.
        if status == AgentStatus::Running
            && let Some(card) = self.ask_card.as_mut()
            && card.pane() == pane
            && card.back_to_work()
        {
            card.unsettle(Instant::now());
            self.hold_the_pointer(ctx);
            ctx.notify();
        }
        self.withdraw_an_ended_ask_card(ctx);
        reported
    }

    /// Ends the questions held in `pane` when what its agent just reported
    /// says the turn they were asked in is over: an idle or a failure its
    /// hook said, or the end of the command it ran.
    ///
    /// Not the title's: the `✳` Claude Code draws as a permission dialog
    /// opens is the moment it asks, not the turn ending. Nor a running, which
    /// parallel tools and subagents say while the dialog is still up.
    ///
    /// A stop ends only its own session's questions. One terminal can carry
    /// more than one agent's reports — tmux writes every report from any of
    /// its panes to each of its clients, so a Crook pane holding tmux hears
    /// the stop of a Claude Code in another tmux window — and the turn that
    /// ended is the session's that said so, not the other agent's still
    /// waiting in its dialog. A stop that names no session, from a hook
    /// older than the field or one an agent writes without it, ends the
    /// questions asked in the pane's own terminal and none asked inside a
    /// multiplexer, which could be anybody's; those still end when their
    /// hook goes, their time runs out, or the command holding tmux's client
    /// ends. The end of the command is every question's.
    fn end_asks_a_report_ends(
        &mut self,
        pane: PaneId,
        status: AgentStatus,
        session: Option<&str>,
        source: StatusSource,
    ) {
        if self.asks.is_empty() || !matches!(status, AgentStatus::Idle | AgentStatus::Failed) {
            return;
        }
        match source {
            StatusSource::Agent(_) => self.asks.end_turn_in(pane, session),
            StatusSource::CommandEnded(_) => self.asks.end_in(pane, Cause::CommandEnded),
            _ => {}
        }
    }

    /// What a pane's agent has said so far — its status, its question, and
    /// whether that is the idle `crook pane wait --until idle` takes — when
    /// something on the control socket is watching, for
    /// [`Self::tell_watches_the_status`] to tell a change from a repeat.
    ///
    /// `None` when nothing is: an agent reports running around every tool it
    /// calls, and copying its question each time for nobody is waste.
    ///
    /// The idle a title says between a hook's reports is read as the running
    /// it stood in for, since that running is the last the watches were told:
    /// the title saying the agent is at work again is no news to them, and a
    /// stream that said `running` twice over it would be the noise
    /// [`Self::tell_watches_the_status`] keeps out.
    fn said(&self, pane: PaneId) -> Option<(AgentStatus, Option<String>, bool)> {
        if self.watches.is_empty() {
            return None;
        }
        let session = self.tabs.pane(pane)?.session();
        if matches!(session.source, StatusSource::TitleBetweenHooks(_))
            && session.status == AgentStatus::Idle
        {
            return Some((AgentStatus::Running, None, false));
        }
        Some((
            session.status,
            session.message.clone(),
            watch::is_idle(session),
        ))
    }

    /// Tells what the control socket is watching that a pane's status
    /// changed, now that the session has taken it in. `before` is what
    /// [`Self::said`] read before it did.
    ///
    /// Only a change: a stream of the same word is noise, and a wait that
    /// was not answered by a status is not answered by it again. An idle
    /// that becomes the idle a wait takes is a change, though the word is
    /// the same: the idle a title's question ends in is no report that the
    /// turn is over, and the end of its command, which is, finds the status
    /// idle already. Without it a lead's `--until idle` would wait for the
    /// pane to close, and its stream would still say the agent was asking.
    fn tell_watches_the_status(
        &mut self,
        pane: PaneId,
        before: Option<(AgentStatus, Option<String>, bool)>,
    ) {
        let Some((status, message, idle)) = before else {
            return;
        };
        let Some(session) = self.tabs.pane(pane).map(Pane::session) else {
            return;
        };
        let became_idle = !idle && watch::is_idle(session);
        if session.status == status && session.message == message && !became_idle {
            return;
        }
        self.watches.heard(pane, session, watch::Heard::Status);
    }

    /// Takes the status a program's title said, for a pane whose agent has
    /// no hooks to say it with. See [`AgentStatus::from_title`].
    ///
    /// A hook's report outranks it: the hooks know needs-input from idle
    /// where Claude Code's glyph does not, and say what a question is, so a
    /// pane that has ever heard from them keeps listening only to them. And
    /// only a change is a report — the glyph turns several times a second
    /// while the agent works, and each turn is the same running, as each
    /// blink of codex's question is the same question.
    ///
    /// Only to them but for one moment none of their events marks: Esc.
    /// Claude Code interrupts a turn without running a hook, and the running
    /// its hooks said would stay on the row, breathing, until the next
    /// prompt. What it does do is go back to `✳`, so an idle said outright
    /// takes back a hook's running — never its question, which the person
    /// still has to answer, nor a failure — as
    /// [`StatusSource::TitleBetweenHooks`]. Quietly, because the same `✳`
    /// is drawn the moment a permission dialog opens, six seconds ahead of
    /// the notification that asks: no look is asked for, no notice posted and
    /// no wait for idle answered, and the title at work again puts the
    /// running back as it was.
    ///
    /// Idle only ends a running or a question the title said. Claude Code
    /// draws `✳` from the moment it starts, before anybody has asked it
    /// anything, Gemini CLI `◇` and codex its bare folder, and that is the
    /// idle a new tab starts in rather than a turn that ended — the one a
    /// lead's `crook pane wait --until idle` must not be answered by. A
    /// running taken back when its command ended is not the title's any
    /// more either, so the `✳` of the next agent in the same pane waits for
    /// its own `◐` too. A question is news whatever came before it.
    ///
    /// Such a `✳` still says that an agent has come, though, and the
    /// Changes column needs to know where one is to send it a review — most
    /// often before its first turn. So it is kept, as
    /// [`StatusSource::TitleAtStart`]: the status stays the idle the pane
    /// had, and nothing that waits for idle takes it for one.
    ///
    /// A question ends otherwise than a running does. The person answers it
    /// and the agent, as often as not, works on, so an idle the title says
    /// only by no longer asking — codex's folder, which codex shows at work
    /// too when its animations are off — is the question's end and not the
    /// turn's: see [`Self::title_stopped_asking`]. An idle said outright,
    /// Gemini CLI's `◇`, is the turn's end, approved or not.
    fn title_reported(&mut self, pane: PaneId, said: TitleSays<'_>, ctx: &mut ViewContext<Self>) {
        let Some(open) = self.tabs.pane(pane) else {
            return;
        };
        let status = said.status;
        let session = open.session();
        let titled_turn = matches!(session.source, StatusSource::Title(_))
            && matches!(
                session.status,
                AgentStatus::Running | AgentStatus::NeedsInput
            );
        let now = Instant::now();
        let source = match (status, session.source) {
            (AgentStatus::Idle, StatusSource::Agent(_) | StatusSource::TitleBetweenHooks(_))
                if said.outright && session.status == AgentStatus::Running =>
            {
                StatusSource::TitleBetweenHooks(now)
            }
            (AgentStatus::Running, StatusSource::TitleBetweenHooks(_))
                if session.status == AgentStatus::Idle =>
            {
                StatusSource::TitleBetweenHooks(now)
            }
            (_, StatusSource::Agent(_) | StatusSource::TitleBetweenHooks(_)) => return,
            _ if titled_turn && session.status == status => return,
            (AgentStatus::Running | AgentStatus::NeedsInput, _) => StatusSource::Title(now),
            _ if titled_turn && session.status == AgentStatus::NeedsInput && !said.outright => {
                self.title_stopped_asking(pane, ctx);
                return;
            }
            _ if titled_turn => StatusSource::Title(now),
            (_, StatusSource::NoReport | StatusSource::CommandEnded(_)) => {
                StatusSource::TitleAtStart(now)
            }
            _ => return,
        };
        self.agent_reported(pane, status, None, None, None, source, ctx);
    }

    /// Ends a question the title asked, now that a title has come that
    /// does not ask it and does not say what the agent does next.
    ///
    /// Gemini CLI and codex keep a question in their titles for exactly as
    /// long as it is open — codex blinking it — and put something else
    /// there once it is answered. Where that says a status outright, as
    /// Gemini's glyphs do and codex's spinner does in a pane running codex,
    /// [`Self::title_reported`] has taken it. Here it does not: codex's
    /// folder with its animations off, which it shows at work and at rest
    /// alike, or codex where the pane runs it through `npx`, an alias or
    /// `ssh`, whose spinner is any build tool's there and whose folder is
    /// any title at all.
    ///
    /// The question is over all the same, and an amber row nothing would
    /// take back keeps the waiting count and the next-waiting chord on an
    /// agent that has moved on. So idle, which is what the row said of that
    /// agent before it asked — but as
    /// [`StatusSource::TitleStoppedAsking`], which is no report of idle: an
    /// approval is answered and the agent works on, and nothing here can
    /// tell that from a turn that ended, so `crook pane wait --until idle`
    /// and `crook events --follow` are not told the turn is over. The end
    /// of its command is, by [`Self::take_back_a_running_title`].
    fn title_stopped_asking(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let asked = self.tabs.pane(pane).is_some_and(|open| {
            matches!(open.session().source, StatusSource::Title(_))
                && open.session().status == AgentStatus::NeedsInput
        });
        if !asked {
            return;
        }
        self.agent_reported(
            pane,
            AgentStatus::Idle,
            None,
            None,
            None,
            StatusSource::TitleStoppedAsking(Instant::now()),
            ctx,
        );
    }

    /// Takes back a running the title said, or a question it asked, now
    /// that the pane has said the program behind the title is no longer
    /// there to say more.
    ///
    /// A program that sets its glyph says nothing more when it is killed,
    /// crashes or is suspended mid-turn, so the running it last drew would
    /// otherwise stay on the row for good: breathing, repainting, and asking
    /// about a working agent when the tab is closed — and a question would
    /// keep the row amber and counted as waiting. What says it has gone is
    /// the pane: the shell ending the command, the pane's command going back
    /// to a prompt, the first prompt of a shell whose startup files ran it,
    /// or the title being cleared — which Claude Code and Gemini CLI do on
    /// their way out, and which is the only word a shell over `ssh` passes
    /// on. The status goes back to idle as the shell's `D` takes back a
    /// hook's report, and is said to have come from there.
    ///
    /// Only a running or a question, and only the title's: a hook's report
    /// has the emulator's own settle, and an idle has nothing to take back —
    /// but for the one a question left when its title stopped asking
    /// ([`StatusSource::TitleStoppedAsking`]), which says the agent may still
    /// be at work, and the one a title said between a hook's reports
    /// ([`StatusSource::TitleBetweenHooks`]), which says no more. Once the
    /// agent has gone it is not at work, and the idle is the command's end
    /// like any other, which a wait for idle takes.
    fn take_back_a_running_title(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let titled_turn = self.tabs.pane(pane).is_some_and(|open| {
            let session = open.session();
            match session.source {
                StatusSource::Title(_) => matches!(
                    session.status,
                    AgentStatus::Running | AgentStatus::NeedsInput
                ),
                StatusSource::TitleStoppedAsking(_) | StatusSource::TitleBetweenHooks(_) => true,
                _ => false,
            }
        });
        if !titled_turn {
            return;
        }
        self.agent_reported(
            pane,
            AgentStatus::Idle,
            None,
            None,
            None,
            StatusSource::CommandEnded(Instant::now()),
            ctx,
        );
    }

    /// What the desktop's notices take a pane's status to be, while the pane
    /// is open: see [`AgentSession::notified_status`].
    fn notified_status(&self, pane: PaneId) -> Option<AgentStatus> {
        self.tabs
            .pane(pane)
            .map(|pane| pane.session().notified_status())
    }

    /// What a report to a pane is a change from, for the desktop's notice:
    /// the row's status, but for the idle a title said between a hook's
    /// reports ([`StatusSource::TitleBetweenHooks`]), which is read as the
    /// running it stood in for, as [`Self::said`] reads it for the watches.
    ///
    /// A pane the person marked shows that idle as needing input, and the
    /// question the hooks ask after it — the notification six seconds after
    /// a permission dialog's `✳` — would otherwise be no change from it, and
    /// the notice that names the tool would never be posted.
    ///
    /// Needs input, though, while the pane's hook is asking
    /// ([`AgentSession::asking`]): the row has been amber since the hook
    /// asked, and the notice for that was its own. The notification six
    /// seconds later is the same question, and no turn.
    fn shown_before_a_report(&self, pane: PaneId) -> Option<AgentStatus> {
        let open = self.tabs.pane(pane)?;
        let session = open.session();
        if session.asking.is_some() {
            return Some(AgentStatus::NeedsInput);
        }
        if matches!(session.source, StatusSource::TitleBetweenHooks(_))
            && session.status == AgentStatus::Idle
        {
            return Some(AgentStatus::Running);
        }
        Some(session.notified_status())
    }

    /// Whether a report of `status` from `source` leaves the failure a pane's
    /// agent said where it is: a hook's `needs-input` over a hook's `failed`,
    /// with nothing run between — a running would have taken the failure.
    ///
    /// Both are stops, and nothing new has happened between them: the agent
    /// that failed is still stopped where it failed, and what stopped it is
    /// what a person coming back needs to read. Claude Code says exactly this
    /// a minute after a turn an API error ended — "Claude is waiting for your
    /// input", its idle reminder — and an agent that means a new question
    /// after a failure says `running` before it, as it would before any.
    ///
    /// A notification over that failure is the same stop by another road,
    /// and is not taken either: see [`Self::notified`].
    fn failure_stands(&self, pane: PaneId, status: AgentStatus, source: StatusSource) -> bool {
        status == AgentStatus::NeedsInput
            && matches!(source, StatusSource::Agent(_))
            && self.agent_failed(pane)
    }

    /// Whether a pane's agent said it failed, through a hook or
    /// `crook --agent`, and nothing has taken that back since: the agent
    /// saying anything but `needs-input`, or the shell starting the next
    /// command.
    fn agent_failed(&self, pane: PaneId) -> bool {
        self.tabs.pane(pane).is_some_and(|open| {
            let session = open.session();
            session.status == AgentStatus::Failed
                && matches!(session.source, StatusSource::Agent(_))
        })
    }

    /// Posts a desktop notification about a pane whose row just turned to
    /// needs-input or to failed, if one is wanted: `was` is what the row
    /// showed before.
    ///
    /// A *turn*, and it is the row's status rather than the agent's. The
    /// agent saying needs-input again, with another word in its question, is
    /// the same stop and not a new one. And the row turns amber for more than
    /// the agent's needs-input: an agent that says it is done while nobody is
    /// looking, and a bell in a pane with nothing else to say — which is how
    /// an agent without Crook's hooks asks — are a pane waiting on a person
    /// as surely. What decides whether it is posted is [`Self::notify`].
    fn tell_the_desktop(
        &mut self,
        pane: PaneId,
        was: Option<AgentStatus>,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(open) = self.tabs.pane(pane) else {
            return;
        };
        let now = open.session().notified_status();
        if was.is_none_or(|was| was == now) {
            return;
        }
        let session = open.session();
        let name = row_name(session, self.home());
        let (occasion, notice) = match now {
            AgentStatus::NeedsInput => (Occasion::NeedsInput, Notice::needs_input(&name, session)),
            AgentStatus::Failed => (Occasion::Failed, Notice::failed(&name, session)),
            AgentStatus::Idle | AgentStatus::Running => return,
        };
        self.notify(pane, occasion, notice, ctx);
    }

    /// Posts a desktop notification about a pane whose command ended, if it
    /// ran for long enough to be one and one is wanted.
    fn tell_the_desktop_a_command_ended(
        &mut self,
        pane: PaneId,
        exit: Option<i32>,
        took: Option<Duration>,
        ctx: &mut ViewContext<Self>,
    ) {
        // A command the shell did not time is not known to have been long.
        let Some(took) = took.filter(|took| *took >= LONG_COMMAND) else {
            return;
        };
        let Some(open) = self.tabs.pane(pane) else {
            return;
        };
        // What the pane was running is already gone by now — the model hears
        // it stop before it hears it finish — so the name is the row's, which
        // falls back to the directory rather than to `agent 1`.
        let notice = Notice::finished(&row_name(open.session(), self.home()), exit, took);
        self.notify(pane, Occasion::LongCommand, notice, ctx);
    }

    /// Posts `notice` about `pane` when everything that decides it says yes:
    /// the window is behind another one, the person asked for `occasion`, the
    /// Notifications plugin is on, and the pane has been quiet for
    /// [`QUIET`](crate::notify::QUIET) or looked at since it last posted.
    ///
    /// Only while the window is behind another one, because a pane in front
    /// of somebody already has their attention — the row, the chip and the
    /// title are all saying it. The quiet is asked last, so that only a
    /// notification that was really posted starts one.
    fn notify(
        &mut self,
        pane: PaneId,
        occasion: Occasion,
        notice: Notice,
        ctx: &mut ViewContext<Self>,
    ) {
        // A muted pane posts nothing, whatever it has to say: that is what
        // muting it asked for.
        if self
            .tabs
            .pane(pane)
            .is_some_and(|pane| pane.session().muted)
        {
            return;
        }
        if self.window_focused
            || !self.general().notifies_on(occasion)
            || !crate::plugins::notifications::is_on(&self.host)
            || !self.notified.admits(pane, Instant::now())
        {
            return;
        }
        self.notifier.post(notice, ctx.background());
    }

    /// Clears the attention a pane asked for, now that it has it.
    ///
    /// Only the attention: a status is what the agent said, and looking at a
    /// pane that is waiting for an answer does not answer it. A pane that
    /// failed stays failed, and a running command keeps running.
    ///
    /// A person's own mark goes only when they *arrive* — when `before`, the
    /// pane that had the keyboard before the strip moved, is not the one that
    /// has it now. Every action settles through here, including the ones that
    /// move nothing, and "still looking at the tab I marked to come back to"
    /// is exactly the state the mark exists to survive.
    ///
    /// Nothing is attended while the window is behind something else: a pane
    /// the strip moves to then is a pane nobody saw. Coming back to the
    /// window runs this for whichever pane has the keyboard by then, with
    /// the pane that had it on leaving as `before`.
    ///
    /// Looking also ends the pane's desktop-notification quiet, whether or
    /// not it had asked for anything: the banner it posted has been answered
    /// by the person coming to it, so what it says next is news however soon
    /// it comes. See [`Cooldown::seen`].
    fn attend(&mut self, before: Option<PaneId>, ctx: &mut ViewContext<Self>) {
        let Some(pane) = self.looking_at() else {
            return;
        };
        self.notified.seen(pane);
        let arrived = before != Some(pane);
        let asked = self
            .tabs
            .pane(pane)
            .map(Pane::session)
            .is_some_and(|session| session.attention.is_some() || (arrived && session.marked));
        if !asked {
            return;
        }
        self.update_session(pane, ctx, |session| {
            session.attention = None;
            if arrived {
                session.marked = false;
            }
        });
    }

    /// Asks a pane's shell what the word before its caret could become.
    ///
    /// The workspace rather than the field, because the question needs the
    /// terminal *model*: the line goes into a file in the session's own
    /// scratch, and only the model knows where that is.
    fn request_completions(&self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(input) = self.inputs.get(&pane) else {
            return;
        };

        let serial = input.ask_for_completions();
        let line = input.line_to_caret();
        let asked = self.terminals.update(ctx, |model, _| {
            model.request_completions(pane, serial, &line)
        });

        if !asked {
            // A shell with no integration binds nothing, so nothing will ever
            // answer. Saying so once beats a field that looks as though it is
            // thinking.
            log::debug!("pane {pane:?} has no shell that can answer a completion");
        }
        // The list that was showing has gone either way — `ask_for_completions`
        // dropped it — so the frame is worth drawing.
        ctx.notify();
    }

    /// Applies what a pane's shell did.
    ///
    /// A title and a working directory go into the session, which is what makes
    /// the strip's "Command / Conversation" and "Working Directory" say
    /// something true — and, through [`Self::sync_git`], what makes the branch
    /// and diff chips follow a `cd`.
    ///
    /// A shell that ended closes its pane through [`TabAction::ClosePane`],
    /// which is the same path `cmd-w` takes: the pane goes, its tab goes with
    /// it if it was the last pane, and the window goes if that was the last
    /// tab. There is deliberately no second way to close anything.
    ///
    /// A grid that changed is a frame only when [`Self::pane_can_be_seen`]
    /// says so. Everything else here is applied whether or not anybody can see
    /// the pane: it is about the session — what its row says, the clipboard,
    /// the pane closing — and none of that can wait for the tab to be looked
    /// at.
    ///
    /// Whatever is watched from the control socket is told here too, after
    /// the session has taken it in — see [`Self::tell_watches`], and
    /// [`Self::agent_reported`] for a status.
    pub(crate) fn apply_terminal_update(
        &mut self,
        update: &TerminalUpdate,
        ctx: &mut ViewContext<Self>,
    ) {
        let reported = match update {
            // The one update that is about pixels, and the gate that keeps a
            // tab nobody is looking at — or a window nobody can see — from
            // rebuilding the window every time its shell prints. Nothing else
            // is lost by skipping it: the grid is all it changed, and the
            // frame that brings the pane back on screen reads the snapshot
            // the model holds *now*.
            TerminalUpdate::Repainted(pane) => {
                if self.pane_can_be_seen(*pane) {
                    ctx.notify();
                } else {
                    // And its shell builds no snapshot of what it prints next.
                    // Said by the render for every pane it knows, but a shell
                    // that opened since — a restore's arrival, a tab opened
                    // over the control socket — is drawn until told
                    // otherwise, and in a window out of sight no render may
                    // come to tell it.
                    self.terminals.as_ref(ctx).not_drawn(*pane);
                }
                // A full-screen program starting or ending under a find bar
                // takes the bar down, and the keyboard back to the composer.
                // Only under an open one, over a pane somebody can see: the
                // snapshot of any other is built when it is asked for, and
                // asked for here by every repaint, it would be built for every
                // publication again, on this thread. A bar stays open on a
                // tab switched away from, and in a window gone out of sight,
                // and the frame that brings its pane back asks the same
                // question of the snapshot it draws.
                if self.pane_can_be_seen(*pane)
                    && self.find(*pane).is_some_and(PaneFind::is_open)
                    && let Some((_, snapshot)) = self.terminal(*pane, ctx)
                {
                    self.close_find_over_another_screen(*pane, &snapshot);
                }
                // A grid's find answers the grid as it was; what it printed
                // since is searched again, off this thread. Nothing when no
                // bar is open over a grid somebody can see.
                self.search_grid(*pane, ctx);
                self.tabs.pane(*pane).is_some()
            }
            TerminalUpdate::Title(pane, title) => {
                // What the pane runs now, and not what a restore says it ran:
                // a restored pane sits at its shell's prompt until something
                // runs there, and the titles it gets meanwhile are the
                // shell's, not the agent's.
                let agent = self
                    .tabs
                    .pane(*pane)
                    .and_then(|open| open.session().running_command.as_deref())
                    .and_then(crate::agent::program_of);
                let said = title
                    .as_deref()
                    .and_then(|title| AgentStatus::from_title(title, agent));
                let titled = match said.map(|said| said.name) {
                    // A status and nothing more: the name stands, and nothing
                    // on the row moves unless the status does — codex writes
                    // a frame of its spinner ten times a second.
                    Some(None) => self.tabs.pane(*pane).is_some(),
                    // Claude Code's glyph turns in front of the same name
                    // about once a second while it works, and the same name
                    // is a report that changed nothing: `update_session`
                    // asks for no frame for it.
                    Some(Some(name)) => {
                        let name = Some(name.to_owned()).filter(|name| !name.is_empty());
                        self.update_session(*pane, ctx, |session| session.derived_title = name)
                    }
                    None => {
                        let title = title.clone();
                        self.update_session(*pane, ctx, |session| session.derived_title = title)
                    }
                };
                // Before the title is taken as a status: a question it ends
                // gives the row back the status the agent said, which the
                // title then moves as it always has.
                let claude = title.as_deref().and_then(AgentStatus::from_claude_title);
                if self.asks.titled(*pane, claude) {
                    self.asks_changed(ctx);
                }
                if let (Some(said), Some(agent)) = (said, agent)
                    && said.status == AgentStatus::Running
                {
                    self.consider_the_hint(*pane, agent, ctx);
                }
                match said {
                    Some(said) => self.title_reported(*pane, said, ctx),
                    None if title.is_none() => self.take_back_a_running_title(*pane, ctx),
                    None => self.title_stopped_asking(*pane, ctx),
                }
                titled
            }
            TerminalUpdate::WorkingDirectory(pane, directory) => {
                let directory = directory.clone();
                if let Some(input) = self.inputs.get(pane) {
                    input.set_directory(Some(directory.clone()));
                }
                let reported = self.update_session(*pane, ctx, |session| {
                    session.set_local_directory(directory);
                });
                // Where the shells are is what the next window opens in, and
                // a `cd` moves no tab: without this the file said where each
                // pane *started*, and "in their own directories" was true only
                // until somebody used one.
                if reported {
                    self.save_session(ctx);
                    // Into a directory another pane already shows, the git
                    // model has nothing new to read and says nothing; the
                    // branch a pull request goes with is asked here instead.
                    self.forget_moved_pull_requests(ctx);
                }
                reported
            }
            // Through the same `update_session`, which is what takes the pane
            // off this machine: the git model stops tracking a directory no
            // pane has here, the Changes column lets go of it, and a lock this
            // window took on a checkout it was in comes off as a `cd` out of
            // it would take it.
            TerminalUpdate::RemoteDirectory(pane, remote) => {
                let remote = remote.clone();
                let reported = self.update_session(*pane, ctx, |session| {
                    session.set_remote(remote);
                });
                // Saved, so the file says the directory is another machine's
                // and a restore does not start a shell in this one's: see
                // `PaneSnapshot::remote_host`.
                if reported {
                    self.save_session(ctx);
                    self.forget_moved_pull_requests(ctx);
                }
                reported
            }
            TerminalUpdate::Running(pane, command) => {
                let starts = command.is_some();

                let command = command.clone();
                let mut changed_agent = false;
                let reported = self.update_session(*pane, ctx, |session| {
                    changed_agent = session.set_running_command(command);
                });
                // Whatever runs, the line a restore offered here is spent:
                // it was sent, or the person did something else first.
                if starts {
                    self.resume_offers.remove(pane);
                    // A command somebody ran is their word in this tab.
                    self.touch(*pane, ctx);
                } else {
                    self.take_back_a_running_title(*pane, ctx);
                }
                // The agent a pane runs is what the next window offers back,
                // and every Crook update is a restart: an agent that started
                // since the last save would not be in the file the restart
                // reads. Only on a change of agent, though, and not on every
                // command, which would be a write per `ls`.
                if changed_agent {
                    self.save_session(ctx);
                }
                reported
            }
            TerminalUpdate::Closed(pane) => {
                if self.apply(TabAction::ClosePane(*pane), ctx) == TabEffect::CloseWindow {
                    (self.quit)();
                }
                true
            }
            // Straight onto the window's one clipboard, which is the same one
            // `cmd-c` writes: a program that asked for its text to be copied
            // means the clipboard a person will paste from, not a second one.
            TerminalUpdate::ClipboardStore(_, text) => {
                if !self.clipboard.write(text) {
                    log::debug!("a shell asked to write the clipboard, and there is none");
                }
                true
            }
            TerminalUpdate::Bell {
                pane,
                while_running,
            } => self.ring(*pane, *while_running, ctx),
            TerminalUpdate::CommandFinished {
                pane,
                command,
                exit,
                took,
                ran,
                directory,
            } => {
                if *ran {
                    self.remember_command(*pane, command.as_deref(), *exit, directory.clone());
                }
                // Only a line that ran something: ctrl-c at the prompt and an
                // empty Enter are marked too, and neither moves the pane on
                // from what a restore brought back. The plugins hear both,
                // since what they are told is that the shell said so.
                if *ran {
                    self.spend_restored_agent(*pane, ctx);
                    // And its end is the tab's answer. Here rather than
                    // with the `Running` update, which is read off the pane
                    // at rest and never sees an `ls` begin or end.
                    self.touch(*pane, ctx);
                }
                // Before the plugins hear it, as the emulator settles a hook's
                // report before it hands the end over: the row is idle by the
                // time anything is told the command ended.
                self.take_back_a_running_title(*pane, ctx);
                if *ran {
                    self.connection_ran(*pane, *exit, ctx);
                }
                self.command_finished(*pane, *exit, *took, ctx);
                self.tell_the_desktop_a_command_ended(*pane, *exit, *took, ctx);
                true
            }
            TerminalUpdate::Completions(pane, serial, answer) => {
                let Some(input) = self.inputs.get(pane) else {
                    return;
                };
                if input.take_completions(*serial, answer.clone()) {
                    ctx.notify();
                }
                true
            }
            TerminalUpdate::Agent {
                pane,
                status,
                title,
                message,
                session,
            } => {
                // A hook said it, so the plugin, or hooks merged by hand,
                // are there: nothing offers to connect this pane's agent.
                if self.connections.heard(*pane) {
                    ctx.notify();
                }
                self.agent_reported(
                    *pane,
                    *status,
                    title.clone(),
                    message.clone(),
                    session.as_deref(),
                    StatusSource::Agent(Instant::now()),
                    ctx,
                )
            }
            // The same path as a report of idle, attention included: a pane
            // whose command ended while nobody was looking is a pane whose
            // agent stopped, whichever of the two said so.
            TerminalUpdate::AgentSettled(pane) => self.agent_reported(
                *pane,
                AgentStatus::Idle,
                None,
                None,
                None,
                StatusSource::CommandEnded(Instant::now()),
                ctx,
            ),
            TerminalUpdate::Prompted(pane) => {
                self.submit_first_line(*pane, ctx);
                self.take_back_a_running_title(*pane, ctx);
                self.tabs.pane(*pane).is_some()
            }
            TerminalUpdate::Notification { pane, title, body } => {
                self.notified(*pane, title.as_deref(), body.as_deref(), ctx)
            }
            TerminalUpdate::PullRequest { pane, url } => {
                self.pull_request_reported(*pane, url.clone(), ctx)
            }
            // A card up on a question this ends turns to say so, and its
            // buttons wait again, as for any other end: a done can come with
            // no status behind it — a failed or an interrupted tool's — and
            // nothing else would.
            TerminalUpdate::AskDone { pane, fingerprints } => {
                if self.asks.answered_in_agent(*pane, fingerprints) {
                    self.asks_changed(ctx);
                }
                self.tabs.pane(*pane).is_some()
            }
        };

        if !reported {
            // The pane closed between the shell saying something and the main
            // thread hearing it. Nothing to write it into, and nothing wrong.
            log::debug!("a terminal reported {update:?} for a pane that has gone");
        }
        self.tell_watches(update);
    }

    /// Tells what the control socket is watching about the command in
    /// `update`, now that the session has taken it in.
    ///
    /// A command starting and a command finishing are told as they come. A
    /// status is not here: it changes by more roads than one update, a
    /// title's glyph and the end of a command among them, and every one of
    /// them comes through [`Self::agent_reported`]. Nor is a pane closing: a
    /// pane closes by more roads than its shell ending, and every one of
    /// them comes through [`Self::settle`].
    fn tell_watches(&mut self, update: &TerminalUpdate) {
        if self.watches.is_empty() {
            return;
        }
        let (pane, heard) = match update {
            TerminalUpdate::Running(pane, Some(command)) => (*pane, watch::Heard::Started(command)),
            TerminalUpdate::CommandFinished {
                pane,
                command,
                exit,
                took,
                ..
            } => (
                *pane,
                watch::Heard::Finished {
                    command: command.as_deref(),
                    exit: *exit,
                    took: *took,
                },
            ),
            _ => return,
        };
        if let Some(session) = self.tabs.pane(pane).map(Pane::session) {
            self.watches.heard(pane, session, heard);
        }
    }

    /// Whether a frame draws `pane`'s output right now.
    ///
    /// The render's own answer, restated: `body::render` draws the active
    /// tab's panes less the ones a zoom hides, and [`View::render`] draws no
    /// body at all while a section of the sidebar is showing. Asked when a
    /// repaint arrives rather than kept up to date beside the state it
    /// follows, so there is no path — a tab switch, a split, a zoom, a close,
    /// a restore, a plugin switched off under the section it was showing —
    /// that can leave it saying a pane is hidden while the frame draws it.
    ///
    /// A drop asks it as it stands: files let go over the window are word
    /// enough that somebody can see it, whatever the desktop said last. The
    /// repaint and the render ask [`Self::pane_can_be_seen`], which is this
    /// in a window in sight.
    pub(super) fn pane_is_on_screen(&self, pane: PaneId) -> bool {
        self.showing_section().is_none()
            && self
                .tabs
                .active()
                .is_some_and(|tab| tab.panes().is_visible(pane))
    }

    /// Whether anybody can see `pane`'s output: a frame draws it, and the
    /// window it is drawn in is in sight.
    ///
    /// What a repaint is worth a frame for, and what an open find bar's
    /// questions are asked of the snapshot for. The render hands it to the
    /// model, whose readers build no snapshot for a pane it says nobody can
    /// see — see [`TerminalModel::draw_only`] — and so does
    /// [`Self::set_window_occluded`], since a window out of sight may draw
    /// no frame to say it.
    pub(super) fn pane_can_be_seen(&self, pane: PaneId) -> bool {
        !self.window_occluded && self.pane_is_on_screen(pane)
    }

    /// Spends what a restore left in a pane once a command has finished
    /// there: the offer of its resume line, and the agent's name.
    ///
    /// The `Running` update spends them too, but only for a command it saw
    /// running, and it reads the pane at rest: `cd`, `ls` or `git status`
    /// can start and end between two reads. The shell's end-of-command mark
    /// arrives for every command, however quick, so this is what makes a
    /// `cd` out of the directory end the agent's claim on the pane — which is
    /// what keeps the file from naming the agent against a directory its
    /// conversation was never had in. A pane whose agent changed is saved
    /// straight away, for the reason the `Running` update saves one.
    ///
    /// Called only for a mark with a command behind it. The same mark ends a
    /// line that ran nothing, and a person who pressed ctrl-c to clear the
    /// offered line for now has not moved on from it.
    fn spend_restored_agent(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        self.resume_offers.remove(&pane);
        let forgotten = self
            .tabs
            .pane_mut(pane)
            .is_some_and(|pane| pane.session_mut().command_finished());
        if forgotten {
            ctx.notify();
            self.save_session(ctx);
        }
    }

    /// Tells every plugin watching that a command ended.
    ///
    /// The handles come out of the host first and the host is let go of before
    /// any of them is called, because a watcher is handed the whole workspace
    /// and the host is part of it: calling one while the list was still
    /// borrowed would be a borrow of `self` inside a borrow of `self`. Same
    /// reason [`Self::apply`] takes the actions by handle.
    /// Keeps what a pane's command left behind for the suggestion to rank by —
    /// where it started, how it ended, what ran before it — and tells the
    /// pane's field it was the last thing run there. See [`crate::recall`].
    ///
    /// Where it *started*, which is the block's directory and not the pane's:
    /// by the time the end is heard a `cd` has moved the pane on, and a short
    /// command starts and ends in one read of the pty, with no moment between
    /// to look.
    fn remember_command(
        &mut self,
        pane: PaneId,
        command: Option<&str>,
        exit: Option<i32>,
        directory: Option<PathBuf>,
    ) {
        let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
            return;
        };
        let Some(input) = self.inputs.get(&pane) else {
            return;
        };
        let after = input.context().and_then(|context| context.previous);
        crate::recall::remember(crate::recall::Record {
            command: command.to_owned(),
            directory,
            exit,
            at: crate::recall::now(),
            after,
        });
        input.set_previous(Some(command.to_owned()));
    }

    fn command_finished(
        &mut self,
        pane: PaneId,
        exit: Option<i32>,
        took: Option<Duration>,
        ctx: &mut ViewContext<Self>,
    ) {
        let watchers = self.host.watchers(Watch::Commands);
        if watchers.is_empty() {
            return;
        }

        let event = Event::CommandFinished {
            // The plugin gets a number it can key on and nothing it could use
            // to reach the pane; what a `PaneId` *is* is the host's business.
            pane: pane.as_u64(),
            // A status that does not fit a byte is one no shell reports: the
            // wire says `u8` because 0-255 is what a process exits with, and
            // anything else is better read as "it did not say".
            exit: exit.and_then(|status| u8::try_from(status).ok()),
            took_millis: took.map(|took| took.as_millis().min(u128::from(u64::MAX)) as u64),
        };

        for watch in watchers {
            watch(self, &event, ctx);
        }
    }

    /// Tells every plugin watching that a pane rang the bell.
    ///
    /// The same shape as [`Self::command_finished`] and for the same reason:
    /// the handles come out of the host before any of them is called, because
    /// a watcher is handed the whole workspace and the host is part of it.
    fn bell_rang(&mut self, pane: PaneId, while_running: bool, ctx: &mut ViewContext<Self>) {
        let watchers = self.host.watchers(Watch::Bells);
        if watchers.is_empty() {
            return;
        }

        let event = Event::Bell {
            pane: pane.as_u64(),
            while_running,
        };

        for watch in watchers {
            watch(self, &event, ctx);
        }
    }

    /// Applies a tab action, brings the per-tab mouse state back in step, and
    /// repaints if the strip actually moved.
    ///
    /// Every mutation of the strip goes through here, which is what lets the
    /// interaction map be keyed by identity without ever leaking an entry for
    /// a tab that has been closed — and what makes "the strip changed" and
    /// "the window is dirty" the same statement rather than two.
    pub fn apply(&mut self, action: TabAction, ctx: &mut ViewContext<Self>) -> TabEffect {
        let before = self.tabs.focused_pane_id();
        // Written down before it goes, because after it there is nothing left
        // to write down, and kept only once it has gone: a close of every tab
        // there is closes the window instead and leaves the strip as it was.
        let taking = Taking::by(&self.tabs, action);
        let effect = self.tabs.apply(action);
        self.closed.keep(taking, &self.tabs);
        self.settle(effect, before, ctx)
    }

    /// Opens another window, fresh, where the focused pane is working.
    ///
    /// The directory the pane's shell last reported, which is where a new tab
    /// would open. Failing that, the home directory. A pane whose directory
    /// has been deleted since, is one this user cannot enter, or has a name
    /// that is not text would hand the new window a directory it cannot
    /// start in, and that window would never appear, saying why only in its
    /// own log. See
    /// [`crate::new_window::can_start_in`], and [`crate::new_window`] for
    /// why the window is a process of its own.
    fn open_new_window(&self) {
        let Some(directory) = self
            .tabs
            .focused_directory()
            .filter(|directory| crate::new_window::can_start_in(directory))
            .or_else(std::env::home_dir)
        else {
            log::warn!("there is no directory to open a new window in");
            return;
        };
        if let Err(error) = crate::new_window::open(&directory) {
            log::warn!("could not open a new window: {error}");
        }
    }

    /// Brings back what was closed most recently, where it was: a tab, a
    /// whole group, or a pane into the tab it was closed out of. See
    /// [`super::closed`].
    ///
    /// The same snapshots a restart restores from, so it comes back the way a
    /// restored window does: its name and colour, its panes in their split,
    /// each shell in the directory it was in — and each agent that was running
    /// offered its resume line, unsent, in its own pane. The processes are
    /// not brought back; nothing can be. A directory that is gone since is a
    /// pane that starts where a new one would.
    fn reopen_closed_tab(&mut self, ctx: &mut ViewContext<Self>) {
        let before = self.tabs.focused_pane_id();
        let Some((effect, panes)) = self.closed.reopen(&mut self.tabs) else {
            return;
        };
        self.settle(effect, before, ctx);

        // Only the panes that came back: another restored pane that has not
        // spent its line already holds it.
        let offers = crate::session::resume_offers(&self.tabs, |program, resume| {
            self.settings.resume_line(program, resume)
        });
        for (pane, line) in offers.into_iter().filter(|(pane, _)| panes.contains(pane)) {
            self.type_into_input(pane, &line, ctx);
            self.resume_offers.insert(pane, line);
        }
        self.save_session(ctx);
    }

    /// Opens a tab whose shell starts in `directory`.
    ///
    /// The directory is written onto the new session *before* the shells are
    /// synced, and that ordering is the whole of this function. Syncing is the
    /// moment a pty's working directory is decided, and it is the only moment
    /// it can be: Crook records where a shell says it is and never drives it,
    /// so a directory set afterwards would relabel the row while the shell sat
    /// in the old place. It is the same order [`crate::session`] restores in.
    pub fn open_tab_in(&mut self, directory: PathBuf, ctx: &mut ViewContext<Self>) -> TabEffect {
        let before = self.tabs.focused_pane_id();
        let effect = self.tabs.apply(TabAction::New);

        // `New` inserts after the active tab and makes it active, so the
        // focused pane is the one it just made.
        if let Some(pane) = self.tabs.focused_pane_id()
            && let Some(pane) = self.tabs.pane_mut(pane)
        {
            pane.session_mut().working_directory = Some(directory);
        }

        self.settle(effect, before, ctx)
    }

    /// Opens each file the desktop asked Crook to open in a tab of its own,
    /// in the order asked, and brings the window forward onto the last.
    ///
    /// What macOS hands the default terminal: a script double-clicked in
    /// Finder, a file dropped on the Dock icon or opened with Crook. Each one
    /// is a tab like the menu's — after the active one, and in front — whose
    /// shell starts where [`default_terminal::opening`] says, with the line it
    /// says typed into the field and sent at the shell's first prompt, as
    /// `crook tab new`'s is: see [`Self::run_at_first_prompt`]. One that cannot
    /// be opened is a line in the log and no tab.
    ///
    /// The request that launched Crook comes before the window's first frame,
    /// which is before any shell has opened: its tab waits for its shell with
    /// the rest — see [`Self::expect_terminals`] — and its line in its field.
    /// Nothing is lost by coming early.
    ///
    /// [`default_terminal::opening`]: crate::default_terminal::opening
    pub fn open_files(&mut self, files: &[PathBuf], ctx: &mut ViewContext<Self>) {
        let openings: Vec<_> = files
            .iter()
            .filter_map(
                |file| match crate::default_terminal::opening(file, file.is_dir()) {
                    Ok(opening) => Some(opening),
                    Err(why) => {
                        log::warn!("not opening {}: {why}", file.display());
                        None
                    }
                },
            )
            .collect();
        if openings.is_empty() {
            return;
        }
        // In front means on screen, by a person who is looking at Finder: a
        // settings page over the panes, or a window left minimised, would run
        // the script out of sight, and a search box still holding the
        // keyboard would take the first thing they typed at it.
        self.stop_searching();
        self.show_section(None, ctx);
        for opening in openings {
            self.open_tab_in(opening.directory, ctx);
            if let (Some(line), Some(pane)) = (opening.line, self.tabs.focused_pane_id()) {
                self.run_at_first_prompt(pane, line, ctx);
            }
        }
        self.window.bring_forward();
    }

    /// Opens a tab for `crook tab new` beside `beside`, and answers the tab and
    /// the pane in it.
    ///
    /// In `beside`'s group when `grouped`, and never selected: see
    /// [`TabAction::NewBeside`]. `directory` is written onto the new session
    /// before the shells are synced, for the reason [`Self::open_tab_in`]
    /// gives, and so is whatever `prepare` writes — the lineage, the title —
    /// so the session the strip saves is the finished one. A group that had a
    /// `heading` handed in is renamed to it, as the worktree menu renames the
    /// group it opens into after the repository.
    ///
    /// A `beside` that closed while a worktree was being checked out for it
    /// gets a tab of its own beside the active one: the checkout happened and
    /// the tab is still what was asked for, as it is for the menu.
    pub(crate) fn open_worker_tab(
        &mut self,
        beside: TabId,
        grouped: bool,
        directory: Option<PathBuf>,
        heading: Option<String>,
        ctx: &mut ViewContext<Self>,
        prepare: impl FnOnce(&mut AgentSession),
    ) -> Option<(TabId, PaneId)> {
        let (anchor, grouped) = match self.tabs.get(beside) {
            Some(_) => (beside, grouped),
            None => (self.tabs.active_id(), false),
        };
        let before = self.tabs.focused_pane_id();
        let existing: Vec<TabId> = self.tabs.iter().map(Tab::id).collect();
        let effect = self.tabs.apply(TabAction::NewBeside {
            tab: anchor,
            grouped,
        });
        let opened = self
            .tabs
            .iter()
            .find(|tab| !existing.contains(&tab.id()))
            .map(|tab| (tab.id(), tab.panes().focused_id(), tab.group()));

        if let Some((_, pane, group)) = opened {
            if let Some(session) = self.tabs.pane_mut(pane).map(Pane::session_mut) {
                if let Some(directory) = directory {
                    session.working_directory = Some(directory);
                }
                prepare(session);
            }
            if let (Some(group), Some(heading)) = (group.filter(|_| grouped), heading) {
                self.tabs.rename_group(group, heading);
            }
        }

        self.settle(effect, before, ctx);
        opened.map(|(tab, pane, _)| (tab, pane))
    }

    /// Splits a pane off `beside` for `crook pane split`, on `direction`'s
    /// side, and answers the tab and the new pane.
    ///
    /// Never focused, as a tab `crook tab new` opens is never selected: see
    /// [`TabStrip::split_beside`]. `directory`, when there is one, is where
    /// its shell starts in place of `beside`'s, and `prepare` writes the
    /// lineage and the title before the shells are synced, as for
    /// [`Self::open_worker_tab`].
    pub(crate) fn open_worker_split(
        &mut self,
        beside: PaneId,
        direction: Direction,
        directory: Option<PathBuf>,
        ctx: &mut ViewContext<Self>,
        prepare: impl FnOnce(&mut AgentSession),
    ) -> Option<(TabId, PaneId)> {
        let before = self.tabs.focused_pane_id();
        let pane = self.tabs.split_beside(beside, direction)?;
        if let Some(session) = self.tabs.pane_mut(pane).map(Pane::session_mut) {
            if let Some(directory) = directory {
                session.working_directory = Some(directory);
            }
            prepare(session);
        }
        let tab = self.tabs.tab_of(pane);
        self.settle(TabEffect::Changed, before, ctx);
        tab.map(|tab| (tab, pane))
    }

    /// Closes `pane` for `crook pane close`, with no question, and says
    /// whether it went: the caller checked nothing in it is working, which
    /// is when a close asks none. See `control::close`.
    pub(crate) fn close_worker_pane(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) -> bool {
        // Never the window's last pane: the caller's own is open beside it,
        // and a close that would quit is not one a script may ask for.
        if self.tabs.panes().count() < 2 || self.tabs.pane(pane).is_none() {
            return false;
        }
        let effect = self.apply(TabAction::ClosePane(pane), ctx);
        debug_assert_ne!(effect, TabEffect::CloseWindow);
        self.tabs.pane(pane).is_none()
    }

    /// Types `line` into a pane's field, and runs it at the pane's first
    /// prompt.
    ///
    /// Typed now, so the command a tab was opened for is on screen, in the
    /// field, from the moment the tab is — and sent the way Enter sends a
    /// line, once the shell says it is ready for one: see
    /// [`TerminalUpdate::Prompted`]. The wait is the shell's own mark rather
    /// than a clock, and a shell whose integration never marks a prompt keeps
    /// the line in its field for a person to send.
    pub(crate) fn run_at_first_prompt(
        &mut self,
        pane: PaneId,
        line: String,
        ctx: &mut ViewContext<Self>,
    ) {
        self.type_into_input(pane, &line, ctx);
        self.first_lines.insert(pane, line);
    }

    /// Sends the line [`Self::run_at_first_prompt`] typed, if it is still the
    /// line in the field.
    ///
    /// Exactly what Enter does in the field — the editor's submit, then
    /// [`TerminalHandle::submit`], then the list scrolled to the end — so the
    /// line goes into the pane's history and its block like one a person
    /// ran. A field somebody has typed into since is theirs: the line they
    /// changed is not the one that was asked for, and sending theirs for them
    /// would be sending something nobody pressed Enter on.
    fn submit_first_line(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(line) = self.first_lines.remove(&pane) else {
            return;
        };
        let Some(input) = self.inputs.get(&pane) else {
            return;
        };
        if input.editor().text() != line {
            log::info!("pane {pane:?}'s first line was changed before its prompt; not sending it");
            self.connections.abandoned(pane);
            return;
        }
        let Some((terminal, _)) = self.terminal(pane, ctx) else {
            return;
        };
        let Some(line) = input.apply(Intent::Submit, &self.clipboard) else {
            return;
        };
        if terminal.submit(&line) {
            self.connections.sent(pane);
            if let Some(view) = self.pane_blocks(pane) {
                view.apply(ScrollCause::Submit);
            }
        }
        ctx.notify();
    }

    /// The pane whose shell was handed `token` for the control socket, while
    /// that shell runs. See [`crate::control`].
    pub(crate) fn pane_with_token(&self, token: &str, app: &AppContext) -> Option<PaneId> {
        self.terminals.as_ref(app).pane_with_token(token)
    }

    /// The token a pane's shell was handed, for a test that has to ask as it.
    ///
    /// Unix only, as the socket tests that ask are: a Windows test build
    /// would find it unused.
    #[cfg(all(test, unix))]
    pub(crate) fn token_of(&self, pane: PaneId, app: &AppContext) -> Option<String> {
        self.terminals.as_ref(app).token(pane).map(str::to_owned)
    }

    /// Where the worktrees Crook makes are checked out, when this machine has
    /// anywhere to put them.
    pub(crate) fn worktrees_directory(&self) -> Option<&Path> {
        self.worktrees_directory.as_deref()
    }

    /// What the control socket is watching, and who opened the closed tabs
    /// it remembers. See [`crate::control::watch`].
    pub(crate) fn watches(&self) -> &Watches {
        &self.watches
    }

    /// What the control socket is watching, to register a watch in. See
    /// [`crate::control::watch`].
    pub(crate) fn watches_mut(&mut self) -> &mut Watches {
        &mut self.watches
    }

    /// The questions agents' hooks are waiting on. See
    /// [`crate::control::ask`].
    pub(crate) fn asks(&self) -> &Asks {
        &self.asks
    }

    /// The questions agents' hooks are waiting on, to hold or end one in.
    pub(crate) fn asks_mut(&mut self) -> &mut Asks {
        &mut self.asks
    }

    /// The open pane whose shell runs on the terminal numbered `device`. See
    /// [`TerminalModel::pane_with_tty`].
    pub(crate) fn pane_with_tty(&self, device: u32, app: &AppContext) -> Option<PaneId> {
        self.terminals
            .as_ref(app)
            .pane_with_tty(device)
            .filter(|pane| self.tabs.pane(*pane).is_some())
    }

    /// Every open pane whose shell runs on one of the terminals numbered
    /// `devices`, with its tab, in the panel's order: where a question from
    /// inside a multiplexer, which names its clients' terminals, may go.
    pub(crate) fn panes_on(&self, devices: &[u32], app: &AppContext) -> Vec<(TabId, PaneId)> {
        let terminals = self.terminals.as_ref(app);
        self.tabs
            .panes()
            .map(|(tab, pane)| (tab, pane.id()))
            .filter(|(_, pane)| {
                terminals
                    .tty_device(*pane)
                    .is_some_and(|device| devices.contains(&device))
            })
            .collect()
    }

    /// The process id of a pane's shell, while it runs.
    pub(crate) fn shell_pid(&self, pane: PaneId, app: &AppContext) -> Option<u32> {
        self.terminals.as_ref(app).shell_pid(pane)
    }

    /// The device number of the terminal a pane's shell runs on.
    pub(crate) fn tty_device_of(&self, pane: PaneId, app: &AppContext) -> Option<u32> {
        self.terminals.as_ref(app).tty_device(pane)
    }

    /// Turns taking agents' questions on or off, as the setting does, for a
    /// test that has no settings page to press.
    #[cfg(all(test, unix))]
    pub(crate) fn take_agents_questions(&mut self, on: bool, ctx: &mut ViewContext<Self>) {
        let general = GeneralOptions {
            answer_agents_from_crook: on,
            ..self.general()
        };
        self.set_general(general, ctx);
    }

    /// Whether a pane opened by `crook tab new` still has its line waiting
    /// for the shell's first prompt: the command it was opened for has not
    /// been sent yet. See [`Self::run_at_first_prompt`].
    pub(crate) fn waits_for_first_prompt(&self, pane: PaneId) -> bool {
        self.first_lines.contains_key(&pane)
    }

    /// What the newest command a clear let go of in `pane` exited with, or
    /// `None` when no clear there has let go of a command.
    ///
    /// For an answer about the newest command to finish in a pane, when its
    /// history holds none: a command a clear let go of finished all the same,
    /// and one in the history is newer than any a clear let go of.
    pub(crate) fn cleared_exit(&self, pane: PaneId) -> Option<Option<i32>> {
        self.cleared_exits.get(&pane).copied()
    }

    /// Whether a pane's shell reports command marks, or `None` when the pane
    /// has no shell running.
    pub(crate) fn shell_marks(&self, pane: PaneId, app: &AppContext) -> Option<bool> {
        self.terminals.as_ref(app).marks(pane)
    }

    /// Whether a pane's shell has marked a prompt, so that its blocks say
    /// whether a command is running: see [`TerminalModel::has_marked`].
    pub(crate) fn shell_has_marked(&self, pane: PaneId, app: &AppContext) -> bool {
        self.terminals.as_ref(app).has_marked(pane)
    }

    /// Opens a tab whose shell starts in `directory`, in `tab`'s group.
    ///
    /// What the worktree menu opens into, and **it is a tab and not a pane**.
    /// A worktree opened from a tab belongs *with* that tab: it is the same
    /// repository, one checkout over, and the panel says so by folding the two
    /// under one heading. It used to say so by splitting the tab, and that was
    /// the wrong claim: a split puts two agents in one rectangle, half a
    /// window each, sharing a keyboard — which is a thing a person asks for
    /// when they want to watch two things at once, not what "give this branch
    /// a checkout of its own" means. Belonging together and being on screen
    /// together are two different statements and only the first one was ever
    /// true here.
    ///
    /// The group is made the moment the second checkout arrives and pruned
    /// when its last member closes, so there is no group to make first and
    /// none to tidy away.
    ///
    /// A tab that closed while git was checking the worktree out gets a tab of
    /// its own, as it always did. The checkout happened and it is still what
    /// was asked for; only the place to put it has gone.
    pub fn open_tab_in_group_of(
        &mut self,
        tab: TabId,
        directory: PathBuf,
        ctx: &mut ViewContext<Self>,
    ) -> TabEffect {
        if self.tabs.get(tab).is_none() {
            return self.open_tab_in(directory, ctx);
        }

        let before = self.tabs.focused_pane_id();
        let effect = self.tabs.apply(TabAction::NewInGroupOf(tab));

        // The directory before the shells are synced, for the reason
        // `open_tab_in` writes it there: syncing is the moment a pty's
        // working directory is decided.
        if let Some(pane) = self.tabs.focused_pane_id()
            && let Some(pane) = self.tabs.pane_mut(pane)
        {
            pane.session_mut().working_directory = Some(directory);
        }

        // The repository is a better heading than the tab the group was made
        // around: what the checkouts under it have in common is the repository,
        // and the tab's own name is already on its row. Only when the menu
        // read one — it is the menu's own answer, and a group named after the
        // tab is what the strip already fell back to.
        if let (Some(group), Some(repository)) = (
            self.tabs.get(tab).and_then(Tab::group),
            self.tab_menu.repository.clone(),
        ) {
            self.tabs.rename_group(group, repository);
        }

        self.settle(effect, before, ctx)
    }

    /// Everything that happens after the strip has moved, whatever moved it.
    ///
    /// `before` is the pane that had the keyboard before it moved, which is
    /// the one fact the settled strip cannot recover and the one a person's
    /// mark is cleared by: see [`Self::attend`].
    fn settle(
        &mut self,
        effect: TabEffect,
        before: Option<PaneId>,
        ctx: &mut ViewContext<Self>,
    ) -> TabEffect {
        // A pane that went while the question was up — its shell exited — has
        // nothing left to end, and a question left with nobody on it goes.
        // See `Question::forget_closed`.
        if let Some(question) = self.closing.as_mut()
            && !question.forget_closed(&self.tabs)
        {
            self.closing = None;
            self.sync_input_keys();
        }
        // A pane this action opened is news in its tab, as a chat somebody
        // just started is the one on top: told from the rest by having no
        // interaction state yet, which the line below gives it. One instant
        // for all of them, so a group reopened whole keeps its order.
        let opened_at = SystemTime::now();
        let opened: Vec<PaneId> = self
            .tabs
            .panes()
            .map(|(_, pane)| pane.id())
            .filter(|pane| !self.interactions.contains_key(pane))
            .collect();
        for pane in opened {
            if let Some(pane) = self.tabs.pane_mut(pane) {
                pane.session_mut().touch(opened_at);
            }
        }
        self.sync_interactions();
        self.sync_git(ctx);
        self.sync_terminals(ctx);
        // Every road a pane closes by, and every tab that opens, comes
        // through here: what the control socket is watching hears of both,
        // and a tab `tab.new` opened that closed is remembered for a wait
        // asked after it. A question asked in a pane that closed is over,
        // and is told so before the pane is told closed: a stream anchored
        // on the pane ends with that line.
        self.asks.forget_closed(&self.tabs);
        self.mirror_asks(ctx);
        self.tell_watches_the_asks();
        self.watches.settled(&self.tabs);
        self.withdraw_an_ended_ask_card(ctx);
        self.follow_changes(ctx);
        // After the strip has moved, so "which pane is being looked at" is the
        // answer for the state the frame is about to draw. Every action comes
        // through here, which is what makes looking at a pane the one and only
        // thing that quiets its bell — and what brings the row it selected
        // into view whichever gesture selected it. The window's focus cannot
        // change inside an action, so the pane looked at before is `before`
        // whenever the window is in front and nothing when it is not.
        self.report_focus(before.filter(|_| self.window_focused), ctx);
        self.attend(before, ctx);
        // A tab opened, pinned, grouped or dropped somewhere is put where the
        // sort has it, when the list is sorted.
        self.keep_sorted(ctx);
        self.scroll_row_into_view();
        // After the strip has moved, which is every way a pane closes: the
        // last one working in a checkout this window locked may just have.
        // A window closing with its last tab is not one of them — the strip
        // keeps that tab — and its locks come off with the process instead.
        self.release_vacated(ctx);
        // A find bar over a grid that has just come on screen answers the grid
        // as it was when it went off: its repaints were not searched meanwhile.
        self.search_grids_on_screen(ctx);

        // An action that changed nothing repaints nothing: holding down
        // cmd-alt-left on the leftmost tab must not put the window on a
        // key-repeat render loop — and writes no session file either.
        if effect == TabEffect::Changed {
            self.save_session(ctx);
            ctx.notify();
        }
        effect
    }

    /// What a keystroke means, if it means anything.
    ///
    /// Bindings produce exactly the values the mouse produces — there is no
    /// second code path for the keyboard, which is what stops a shortcut from
    /// drifting away from the button beside it. That is also why this returns
    /// a [`WorkspaceAction`] rather than a [`TabAction`]: one binding moves
    /// the tabs themselves rather than a tab, and giving it its own dispatch
    /// path would be exactly the second code path.
    ///
    /// **Ask once per keystroke.** A sequence like `ctrl+k ctrl+s` is spelled
    /// over two presses, so this writes down the chords of one that is half
    /// typed — asking twice about the same press is a second press as far as
    /// the sequence is concerned. The window delegate asks once, which is what
    /// this is for.
    pub fn action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        // Every key puts a name card away, and a bound one never reaches the
        // element tree that would otherwise do it. The action it runs draws
        // the frame the card is gone from. See [`tooltip`](super::tooltip).
        self.tips.put_away();
        // **The question a close asks owns its keys, before even a
        // recording.** It is the one thing that can come up over anything —
        // the desktop asks a window to close whatever is showing in it — and
        // it is modal: a key that reached the recorder, the palette or a
        // field under it would be answered by something the person cannot
        // see is still listening. Escape cancels, Tab and the arrows move
        // between its two buttons, and Enter and Space press the one the
        // keyboard is on, which starts as Cancel — and none of the way to End
        // opens until the keyboard has been still for a moment, so that keys
        // typed on after a stray close cannot find it. See [`closing`].
        if let Some(question) = self.closing.as_ref()
            && let Some(action) = closing::action_for(question, keystroke)
        {
            return Some(action);
        }

        // **The card an agent's question is answered on owns every key next,**
        // for the same reasons, and one more: a key it let through to a
        // palette or a pane under it could be the Enter that answers the
        // agent's own dialog. Escape is Not now, and nothing that answers
        // opens until the keyboard has been still. See [`answering`].
        if let Some(card) = self.ask_card.as_ref()
            && let Some(action) = answering::action_for(
                card,
                &self.asks,
                self.tabs.pane(card.pane()).is_some(),
                keystroke,
                Instant::now(),
            )
        {
            return Some(action);
        }

        // Whatever has the keyboard once the card is down, or once the
        // header's "N waiting" has handed it to a pane, waits for it to be
        // still, as the card did: see [`Self::close_ask_card`]. The list a
        // card goes back to is one of them, but for its Escape: the second
        // of two that walk back from a card to nothing would otherwise be
        // lost, and closing the list hands nothing to anything that answers.
        let walking_back = self.ask_card.is_none()
            && self.ask_list.is_some()
            && keystroke.key == "escape"
            && keystroke.modifiers.is_empty();
        if let Some(until) = self.keys_held.get() {
            let now = Instant::now();
            if now < until && !Recording::is_a_modifier(keystroke) && !walking_back {
                self.keys_held.set(Some(now + closing::SETTLE));
                return Some(super::action::AskAction::TooSoon.into());
            }
            if now >= until {
                self.keys_held.set(None);
            }
        }

        // **The list of every question owns every key, as the card does,**
        // and for the card's reasons: the pane under it may be an agent's
        // with its dialog up. Its keys only move and open; see
        // [`answer_list`].
        if self.ask_card.is_none()
            && let Some(list) = self.ask_list.as_ref()
            && let Some(action) = answer_list::action_for(list, &self.asks, keystroke)
        {
            return Some(action);
        }

        // **A binding being recorded owns the keyboard, before everything
        // else.** Every key pressed while the recorder is up is being spelled
        // rather than pressed: it must not reach a pane, a panel, the search
        // box or the bindings, because a chord one of those took is a chord
        // nobody could ever record. That is what makes "any key on any action"
        // true rather than "any key nothing else wanted".
        if self.recording.borrow().is_some() {
            return self.record(keystroke);
        }

        // **A sequence that has been started owns the next keystroke**, before
        // anything else in the window can want it. That is what chord mode is:
        // a person who has pressed the first half of `ctrl+k ctrl+s` is
        // spelling one binding, and a panel that took the second half would
        // leave them holding half a chord they cannot finish.
        if !self.pending_keys.borrow().is_empty() {
            return self.bound(keystroke);
        }

        // **The panel takes the keyboard while it is up.** Before the bindings
        // and before anything a pane would see: Warp's chooser moves its
        // selection with the arrow keys, and a keystroke that both moved the
        // selection and recalled a line of shell history would be worse than
        // either. `sync_input_keys` closes the other half of the same door by
        // taking the keyboard away from the focused pane's field.
        if self.panel.open
            && let Some(action) = self.panel_action_for(keystroke)
        {
            return Some(action);
        }

        // A plugin's floating surface, while one is up. Before the bindings
        // for the same reason the panel is: a palette that is showing owns its
        // arrow keys, and a keystroke that both moved its selection and did
        // something to the window would be worse than either. A surface that
        // does not claim this keystroke lets it fall through, so `cmd+t` still
        // opens a tab over an open palette.
        if let Some(action) = self.host.keys_for(keystroke) {
            return Some(WorkspaceAction::Run(action));
        }

        // **The menu a tab opens owns the same two keys while it is up**, and
        // for the reason the search box's are claimed here rather than left to
        // the field: [`TextField`](super::text_field::TextField) answers
        // Escape by emptying itself and Enter by doing nothing, so a popup
        // whose branch field has the keyboard has no way out that is not a
        // pointer. Before the bindings, because a modal popup's Escape is not
        // a chord anything else in the window may take.
        if let Some(action) = self.tab_menu_action_for(keystroke) {
            return Some(action);
        }

        // **And the menu a block opens owns Escape while it is up**, for the
        // same reason and in the same place: it is modal, and a modal popup's
        // way out is not a chord anything else in the window may take.
        if let Some(action) = self.block_menu_action_for(keystroke) {
            return Some(action);
        }

        // **The search box owns its two ways out while it is being typed
        // into**, and it owns them here rather than in the field because the
        // field has nowhere to hand the keyboard back to: see
        // [`tabs_panel::search`]. Before the bindings, like the panel above —
        // and after them nothing would be left, since Escape and Enter are
        // nobody's chord and would fall through to the pane's shell.
        if self.search_takes_keys()
            && let Some(action) = self.search_action_for(keystroke)
        {
            return Some(action);
        }

        // **Tabs brought up over a narrow window's work go on Escape**, as
        // every other surface floated over the work does. After the search
        // box and the tab menus, which are inside the panel and walk back
        // out one step at a time: the first Escape leaves the box, the next
        // puts the panel away.
        if self.tabs_panel_floats() && keystroke.is_bare("escape") {
            return Some(SettingsAction::CloseTabsDrawer.into());
        }

        // The comment field in the Changes column owns the same two keys
        // while it has the keyboard, for the same reason.
        if self.changes_takes_keys()
            && let Some(action) = self.changes_action_for(keystroke)
        {
            return Some(action);
        }

        // And the column's rows own the keys that walk them while a person
        // has put the keyboard there: before the section's, which is behind
        // the column, and before the find bar and the selected block, which
        // belong to the pane it is beside.
        if let Some(action) = self.column_action_for(keystroke) {
            return Some(action);
        }

        // **The settings page owns the keys that move about it** while it is
        // showing: Tab and the arrows between the search box, the rail and
        // the controls, Enter and Space to press the one the keyboard is on,
        // Escape to walk back out. Before the find bar and the selected block
        // because both belong to a pane the section has covered, and a key
        // aimed at a page on screen must not land in one that is not. See
        // [`settings_page::focus`].
        if let Some(action) = self.settings_action_for(keystroke) {
            return Some(action);
        }

        // The find bar owns Escape and Enter while it has the keyboard, for
        // the reason the search box owns its two: the field answers Escape by
        // clearing itself and Enter by nothing, and neither of those is a way
        // to close the bar or step to the next match. It owns the two chords
        // that flip its switches as well, which the field has no use for and
        // which come before the bindings for the reason Escape does: a person
        // typing a query is talking to the bar. Everything else typed into it
        // is the query and is left to the field.
        if self.find_takes_keys()
            && let Some(action) = self.find_action_for(keystroke)
        {
            return Some(action);
        }

        // A selected block owns Escape and the copy chord: Escape lets go of
        // it, and the copy chord takes it — both keys that would otherwise go
        // to the shell under it. Before the bindings, because a modal-feeling
        // selection's Escape is not a chord anything else may take.
        if let Some(action) = self.block_selection_action_for(keystroke) {
            return Some(action);
        }

        self.bound(keystroke)
    }

    /// What a keystroke means to the section of the sidebar that is showing,
    /// if it means anything.
    ///
    /// Only while the section is what the keyboard reaches: nothing is up
    /// over it, the Themes panel beside it is shut — it takes every key while
    /// it is up — and no comment is being typed in the Changes column, nor
    /// the keyboard put in that column.
    fn settings_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        let focus = self.section_focus()?;
        if !self.section_holds_keys() {
            return None;
        }
        let key = settings_page::focus::key_for(focus.place(), keystroke)?;
        Some(SettingsAction::Key(key).into())
    }

    /// Where the keyboard is in the section of the sidebar that is showing,
    /// if one is.
    pub(super) fn section_focus(&self) -> Option<settings_page::focus::Focus> {
        self.showing_section()?;
        let key = self.section.as_deref()?;
        Some(self.page.focus_of(key))
    }

    /// Whether the section of the sidebar that is showing is what the
    /// keyboard reaches: one is showing, nothing is up over it, the Themes
    /// panel beside it is shut — it takes every key while it is up — and the
    /// keyboard is not in the Changes column, its comment field or its rows.
    pub(super) fn section_holds_keys(&self) -> bool {
        self.showing_section().is_some()
            && !self.panel.open
            && !self.a_popup_is_open()
            && !self.changes_takes_keys()
            && !self.column_takes_keys()
    }

    /// Does what a key the section took means, against the controls and the
    /// rows the last frame drew.
    ///
    /// One walk for every section: the box, the list — the settings' rail of
    /// pages, the plugins, the Store's offers — and the controls of the page
    /// beside it, with what the sidebar ends in first among them. The one
    /// difference is where Down from the box goes. The settings' query
    /// finds controls, so it goes to the first of them; the other two
    /// sections' queries find rows, so it goes to the list.
    fn settings_key(&mut self, key: SettingsKey, ctx: &mut ViewContext<Self>) {
        let Some(focus) = self.section_focus() else {
            return;
        };
        let Some(section) = self.section.clone() else {
            return;
        };
        let finds_controls = section == SETTINGS_SECTION;
        match (focus.place(), key) {
            // An empty box is the way out; a box with words in it empties
            // first, which is what Escape did to it before it was taken here.
            (Place::Search, SettingsKey::Escape) => {
                let (_, search) = self.field(&section, "search");
                if search.editor().text().is_empty() {
                    self.handle_action(&WorkspaceAction::ShowSection(None), ctx);
                    return;
                }
                search.edit(crate::editor::Editor::clear);
                focus.changed();
            }
            // Onto the list only while it lists something: a query that
            // found nothing leaves no row for the ring to be around — and
            // then onto what the sidebar ends in, where there is something.
            (Place::Search, SettingsKey::Next) => {
                if focus.has_rows() {
                    focus.put(Place::Rail);
                } else if focus.has_controls() {
                    focus.first_control();
                } else {
                    return;
                }
            }
            (Place::Search, SettingsKey::Down | SettingsKey::Press) => {
                if !finds_controls && focus.has_rows() {
                    focus.put(Place::Rail);
                } else if focus.has_controls() {
                    focus.first_control();
                }
            }
            (Place::Search, _) => return,

            (Place::Rail, SettingsKey::Previous | SettingsKey::Escape) => focus.put(Place::Search),
            (Place::Rail, SettingsKey::Next) => {
                if focus.has_controls() {
                    focus.first_control();
                }
            }
            // A row that is pressed rather than chosen — the Plugins list's
            // fold, its link to the Store — is pressed by Enter and Space and
            // by nothing else: arriving on it with an arrow only stands on
            // it. See `Stop::list_press`.
            (Place::Rail, SettingsKey::Press) if focus.row_press().is_some() => {
                if let Some(press) = focus.row_press() {
                    self.handle_action(&press, ctx);
                    focus.changed();
                }
            }
            // On the settings' rail Enter and Right go into the page, as they
            // did; their controls are preferences. On a list of plugins or
            // offers they do nothing: the row is chosen already, and the card
            // beside it opens with Install or the plugin's switch first, so
            // a second Enter would install or switch something off. Reaching
            // a card's controls takes a Tab, which is a step nobody makes by
            // pressing a key twice.
            (Place::Rail, SettingsKey::Press | SettingsKey::Right) => {
                if !finds_controls || !focus.has_controls() {
                    return;
                }
                focus.first_control();
            }
            (
                Place::Rail,
                SettingsKey::Up | SettingsKey::Down | SettingsKey::Home | SettingsKey::End,
            ) => {
                // From the row chosen since the last frame, so a second Down
                // before the page is drawn again goes one further; the row it
                // lands on is chosen by the action a click on it sends.
                if let Some(choose) = focus.choose(key) {
                    self.handle_action(&choose, ctx);
                    focus.changed();
                }
            }
            (Place::Rail, SettingsKey::Left) => return,

            (Place::Control, SettingsKey::Escape) => focus.put(Place::Search),
            (Place::Control, SettingsKey::Previous) if focus.is_on_first() => {
                if focus.has_rows() {
                    focus.put(Place::Rail)
                } else {
                    focus.put(Place::Search)
                }
            }
            (Place::Control, SettingsKey::Next | SettingsKey::Down) => {
                focus.step(1);
            }
            (Place::Control, SettingsKey::Previous | SettingsKey::Up) => {
                focus.step(-1);
            }
            (Place::Control, SettingsKey::Home) => focus.first_control(),
            (Place::Control, SettingsKey::End) => focus.last_control(),
            (Place::Control, SettingsKey::Press | SettingsKey::Left | SettingsKey::Right) => {
                let keys = focus.keys().unwrap_or_default();
                let action = match key {
                    SettingsKey::Left => keys.left,
                    SettingsKey::Right => keys.right,
                    _ => keys.press,
                };
                if let Some(action) = action {
                    self.handle_action(&action, ctx);
                    focus.changed();
                }
                return;
            }
        }
        focus.scroll_into_view();
        self.sync_input_keys();
        ctx.notify();
    }

    /// Puts the keyboard on the first control the settings page draws, as
    /// arriving at a row from the palette does: the row is what was asked
    /// for, and Space is then what changes it.
    pub(crate) fn focus_first_setting(&mut self, ctx: &mut ViewContext<Self>) {
        self.focus_setting_at(0, ctx);
    }

    /// Puts the keyboard on the settings page's control at `at`, in the order
    /// the page draws them, for a run taking a picture of the ring — see
    /// `--focus-setting`. Settled against the page when it is next drawn.
    pub fn focus_setting_at(&mut self, at: usize, ctx: &mut ViewContext<Self>) {
        let Some(focus) = self.section_focus() else {
            return;
        };
        focus.control_at(at);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Puts the keyboard on the list of the section that is showing, for a
    /// run taking a picture of the ring on it — see `--focus-list`.
    pub fn focus_section_list(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(focus) = self.section_focus() else {
            return;
        };
        focus.put(Place::Rail);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Puts the keyboard in the Changes column, on its control at `at`, for
    /// a run taking a picture of the ring — see `--focus-changes`.
    pub fn focus_changes_at(&mut self, at: usize, ctx: &mut ViewContext<Self>) {
        self.apply_changes_action(ChangesAction::TakeKeys, ctx);
        for _ in 0..at {
            self.changes.walk(SettingsKey::Next);
        }
        self.sync_input_keys();
        ctx.notify();
    }

    /// What a keystroke means to a selected block, if anything.
    ///
    /// Only ever when a block is selected in the focused pane, and never over
    /// an open find bar, which owns those keys itself. The copy chord is
    /// declined while the pointer has selected text, because that selection is
    /// what a copy takes then and the block selection is the quieter of the
    /// two.
    fn block_selection_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        // A section covers the panes, and the block with them; the keyboard
        // in the Changes column is not the pane's.
        if self.find_takes_keys() || self.showing_section().is_some() || self.column_takes_keys() {
            return None;
        }
        let pane = self.tabs.focused_pane_id()?;
        self.pane_blocks(pane)?.selected()?;

        if keystroke.key == "escape" && keystroke.modifiers.is_empty() {
            return Some(WorkspaceAction::Block(BlockAction::ClearSelection(pane)));
        }

        let text_selected = self
            .interaction(pane)
            .is_some_and(|interaction| interaction.selection.has_selection());
        if !text_selected && is_copy_chord(keystroke) {
            return Some(WorkspaceAction::Block(BlockAction::CopySelection(pane)));
        }
        None
    }

    /// What a keystroke means to the find bar, if it means anything.
    ///
    /// Three keys and two chords. Escape closes it, Enter steps to the next
    /// match and Shift-Enter to the previous one: Enter rather than a chord
    /// because the bar has the keyboard and a person in it expects Enter to
    /// move, the way it does in every find bar there is. The chords flip its
    /// two switches — see [`find_switch_chord`] — because saying how a query
    /// should match is something done in the middle of typing it.
    fn find_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        let pane = self.tabs.focused_pane_id()?;
        let modifiers = keystroke.modifiers;
        let action = match keystroke.key.as_str() {
            "escape" if modifiers.is_empty() => FindAction::Close,
            "enter" if modifiers.is_empty() => FindAction::Step { forward: true },
            "enter" if modifiers.shift && !modifiers.ctrl && !modifiers.alt && !modifiers.cmd => {
                FindAction::Step { forward: false }
            }
            _ => find_switch_for(keystroke, Platform::current())?,
        };
        Some(WorkspaceAction::Find { pane, action })
    }

    /// What a keystroke does to a recording, which is one of four things.
    ///
    /// VSCode's recorder, and its keys: Escape puts the binding back the way
    /// it was, Enter keeps what has been spelled, a modifier held on its own is
    /// somebody reaching for a chord rather than pressing one, and everything
    /// else is written down. Escape and Enter are therefore the two keys this
    /// page cannot record — VSCode's file can bind them and so can Crook's,
    /// which is what the path to the file on the page is for.
    fn record(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        // A recording with nothing drawing it would be a window that has
        // quietly stopped answering the keyboard. It cannot arise from the
        // page — every way out of the settings ends the recording — and if it
        // ever does, the recording ends here and the keystroke goes on to
        // whatever would have had it.
        if !self.is_settings_page_open() {
            self.recording.borrow_mut().take();
            return None;
        }

        if keystroke.is_bare("escape") {
            return Some(SettingsAction::StopRecording.into());
        }
        if keystroke.is_bare("enter") {
            return Some(SettingsAction::KeepBinding.into());
        }
        // Swallowed rather than written down, and nothing is repainted for it:
        // the row says the same thing before and after Shift goes down.
        if Recording::is_a_modifier(keystroke) {
            return Some(WorkspaceAction::Chord);
        }

        self.recording.borrow_mut().as_mut()?.press(keystroke);
        Some(SettingsAction::RecordedKey.into())
    }

    /// Starts recording a chord for `command`, as the page's own button does.
    ///
    /// Public for the run that is taking a picture of the recorder — see
    /// `--record` — which is the same reason the theme panel can be opened
    /// from outside. Nothing is recorded by starting: the keys still have to
    /// be pressed, and nothing is written until they are kept.
    pub fn start_recording(&mut self, command: ActionName, ctx: &mut ViewContext<Self>) {
        *self.recording.borrow_mut() = Some(Recording::new(command));
        ctx.notify();
    }

    /// The binding being recorded, for the page that draws it.
    pub fn recording(&self) -> Option<Recording> {
        self.recording.borrow().clone()
    }

    /// What the keybindings make of a keystroke.
    ///
    /// The person's file, the shipped table and what the plugins asked for,
    /// resolved together — see [`crate::keybindings`], which is where the
    /// order between them is decided. Nothing here reaches what a *pane* does
    /// with a key: a chord nothing is bound to returns `None` and the
    /// keystroke goes on to the field and the shell, exactly as it did before
    /// anybody wrote a binding down.
    fn bound(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        let mut keys = self.pending_keys.borrow().clone();
        keys.push(keystroke.clone());

        match self.keybindings.resolve(&keys, &self.key_context()) {
            Resolution::Command(name) => {
                self.pending_keys.borrow_mut().clear();
                self.command_named(&name)
            }
            // Half a sequence. The keystroke is consumed — it must not reach
            // the shell, since the person is in the middle of a chord — and
            // the window waits for the next one.
            Resolution::Chord => {
                *self.pending_keys.borrow_mut() = keys;
                Some(WorkspaceAction::Chord)
            }
            // A sequence nothing completes ends the chord and costs the key
            // that ended it, which is VSCode's behaviour: the alternative is
            // the second half of an abandoned chord arriving in a shell.
            Resolution::Nothing => {
                let waiting = !self.pending_keys.borrow().is_empty();
                self.pending_keys.borrow_mut().clear();
                waiting.then_some(WorkspaceAction::Chord)
            }
        }
    }

    /// What a command name does, right now.
    ///
    /// The window's own go through [`Self::command`] rather than
    /// through the host, even though `crook/window` registers every one of
    /// them: those can *decline* — closing a pane when there is no focused
    /// one — and a chord that declines goes on to the shell. An action
    /// dispatched through the host has no way to say so.
    ///
    /// A name nothing answers to is a chord that does nothing, and is not
    /// passed on to the pane: a person who bound a chord meant to take it away
    /// from the shell.
    fn command_named(&self, name: &crate::plugin::ActionName) -> Option<WorkspaceAction> {
        if let Some(binding) = crate::plugins::window::binding_for(name) {
            return self.command(binding);
        }
        self.host.action(name).map(WorkspaceAction::Run)
    }

    /// What one of Crook's own commands does, right now.
    ///
    /// Split out of [`Self::action_for`] so that the keyboard is not the only
    /// way to reach it: `crook/window` registers every one of these under a
    /// name, and its handlers come back through here. One implementation, two
    /// entry points — a palette entry and a chord cannot drift apart, which is
    /// the same rule the mouse and the keyboard already follow.
    ///
    /// `None` where the command does not apply — closing a pane when there is
    /// no focused one. From a chord that means the keystroke goes on to the
    /// shell, which is what a person pressing a chord the window has no use
    /// for expects.
    pub fn command(&self, binding: Binding) -> Option<WorkspaceAction> {
        let tab = match binding {
            Binding::NewTab => TabAction::New,
            // Declined with nothing to bring back, so the chord reaches the
            // shell rather than being eaten by a command that does nothing.
            Binding::ReopenClosedTab => {
                return (!self.closed.is_empty()).then_some(WorkspaceAction::ReopenClosedTab);
            }
            // Never declined: there is always somewhere to open it, the home
            // directory when the pane says nothing. See `open_new_window`.
            Binding::NewWindow => return Some(WorkspaceAction::NewWindow),
            // Warp's `pane_group:close_current_session`: the pane goes, and
            // the tab only goes with it when it was the tab's last one.
            Binding::ClosePane => TabAction::ClosePane(self.tabs.focused_pane_id()?),
            Binding::SplitRight => TabAction::Split(Direction::Right),
            Binding::SplitDown => TabAction::Split(Direction::Down),
            Binding::PreviousTab => TabAction::Select(self.neighbour(-1)?),
            Binding::NextTab => TabAction::Select(self.neighbour(1)?),
            // A plain select, so the tab comes back on the pane that had the
            // keyboard when it was left, and a folded group stays folded as
            // it does for the digits and next-tab. Declined with one tab:
            // there is nowhere to go back to, and the chord reaches the shell.
            Binding::BackToRecentTab => TabAction::Select(self.tabs.used_before()?),
            Binding::MoveTabLeft => TabAction::MoveLeft,
            Binding::MoveTabRight => TabAction::MoveRight,
            // Telegram's chord for Telegram's box, and it works from anywhere
            // in the window — including from a section that is not the tabs,
            // which is what makes it one gesture rather than two. See
            // `apply_search`.
            Binding::SearchTabs => return Some(SearchAction::Focus.into()),
            // The sidebar chord every editor uses for the same gesture: move
            // the list of things you are working on out of the way, or back.
            // The binding every application on all three platforms uses for
            // this, and the one Warp binds `ShowSettings` to. A second press
            // navigates to the settings rather than toggling them away, which
            // is what a person pressing it twice means.
            Binding::OpenSettings => {
                return Some(WorkspaceAction::ShowSection(
                    self.host.sidebar_section_id(SETTINGS_SECTION),
                ));
            }
            // The zoom chords are not tab actions: they change the font the
            // whole window is drawn in, and the size lives in the settings
            // beside the theme.
            Binding::ZoomIn => {
                return Some(
                    SettingsAction::SetFontSize(self.general().zoomed(FONT_SIZE_STEP)).into(),
                );
            }
            Binding::ZoomOut => {
                return Some(
                    SettingsAction::SetFontSize(self.general().zoomed(-FONT_SIZE_STEP)).into(),
                );
            }
            Binding::ZoomReset => {
                return Some(SettingsAction::SetFontSize(DEFAULT_FONT_SIZE).into());
            }
            // A settings action for the reason the zoom chords are: the
            // answer lives in the general options, and the page's own switch
            // sends the same one. Never declined — hiding a column nobody
            // is looking at is still the thing that was asked for.
            Binding::TogglePanel => return Some(SettingsAction::ToggleTabsPanel.into()),
            // Over whatever the pane draws, the list of commands or the grid;
            // see `apply_find`.
            Binding::FindInOutput => return self.find_open_action(),
            Binding::SelectBlockUp => {
                return Some(WorkspaceAction::Block(BlockAction::SelectUp(
                    self.tabs.focused_pane_id()?,
                )));
            }
            Binding::SelectBlockDown => {
                return Some(WorkspaceAction::Block(BlockAction::SelectDown(
                    self.tabs.focused_pane_id()?,
                )));
            }
            // A direction with no pane beside the focused one on that side —
            // the edge of the tab — comes back as `None`, which is what sends
            // the keystroke on to the shell rather than swallowing it for a
            // move that could not happen.
            Binding::FocusPane(direction) => {
                TabAction::FocusPane(self.tabs.active()?.panes().neighbour(direction)?)
            }
            Binding::CyclePane { forward } => {
                let step = if forward { 1 } else { -1 };
                TabAction::FocusPane(self.tabs.active()?.panes().cycled(step)?)
            }
            Binding::SplitLeft => TabAction::Split(Direction::Left),
            Binding::SplitUp => TabAction::Split(Direction::Up),
            // The four that mean nothing without a split — three move a
            // divider and one hides them all. They decline rather than doing
            // nothing, so the chord goes to the shell on a tab that was never
            // split.
            Binding::GrowPane | Binding::ShrinkPane | Binding::EvenPanes | Binding::ZoomPane
                if !self.tabs.active().is_some_and(|tab| tab.panes().is_split()) =>
            {
                return None;
            }
            Binding::GrowPane => TabAction::NudgePane { grow: true },
            Binding::ShrinkPane => TabAction::NudgePane { grow: false },
            Binding::EvenPanes => TabAction::EvenPanes,
            Binding::ZoomPane => TabAction::ZoomPane,
            // Counting the strip, which is the order the panel draws and the
            // order `next-tab` steps through. A number past the end declines.
            Binding::SelectTab(index) => TabAction::Select(self.tabs.iter().nth(index)?.id()),
            Binding::SelectLastTab => TabAction::Select(self.tabs.iter().last()?.id()),
            Binding::Page { down } => {
                return Some(WorkspaceAction::Block(BlockAction::Page {
                    pane: self.tabs.focused_pane_id()?,
                    down,
                }));
            }
            Binding::ScrollToTop => {
                return Some(WorkspaceAction::Block(BlockAction::ScrollToEnd {
                    pane: self.tabs.focused_pane_id()?,
                    bottom: false,
                }));
            }
            Binding::ScrollToBottom => {
                return Some(WorkspaceAction::Block(BlockAction::ScrollToEnd {
                    pane: self.tabs.focused_pane_id()?,
                    bottom: true,
                }));
            }
            // Declined only with no pane to clear. A pane with nothing in it
            // cleared is still the empty pane that was asked for, the way a
            // scroll to the end a list is already at is not declined either.
            Binding::ClearBlocks => {
                return Some(WorkspaceAction::Block(BlockAction::Clear(
                    self.tabs.focused_pane_id()?,
                )));
            }
            // The four that act on a block rather than on a pane. They ask
            // for the target here rather than leaving it to the handler,
            // because a chord pressed at the prompt with nothing selected has
            // to reach the shell.
            Binding::CopyBlock(part) => {
                self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::Copy(part)));
            }
            Binding::RerunBlock => {
                self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::Rerun));
            }
            Binding::BookmarkBlock => {
                self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::ToggleBookmark));
            }
            Binding::FilterBlock => {
                self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::FilterOutput));
            }
            // Declined where there is nothing to jump to, so the chord a person
            // gave either reaches the shell instead.
            Binding::PreviousBookmark | Binding::NextBookmark => {
                let pane = self.tabs.focused_pane_id()?;
                if !self.pane_blocks(pane)?.has_bookmarks() {
                    return None;
                }
                return Some(WorkspaceAction::Block(BlockAction::JumpToBookmark {
                    pane,
                    older: binding == Binding::PreviousBookmark,
                }));
            }
            Binding::OpenBlockMenu => {
                // Availability asked here rather than left to the handler,
                // which is where the other block commands ask their question
                // too: `open_block_menu` refuses when nothing contributes an
                // entry, and a chord already consumed by then would be one
                // that does nothing and reaches no shell either.
                if !self.block_menu_is_available() {
                    return None;
                }
                let (pane, block) = self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::OpenMenu {
                    pane,
                    block,
                }));
            }
            Binding::ScrollToBlock(edge) => {
                self.block_target()?;
                return Some(WorkspaceAction::Block(BlockAction::ScrollTo(edge)));
            }
            // Declined with nothing to send, like every command here that
            // has nothing to act on, so a chord bound to it reaches the shell.
            Binding::ResumeAgents => {
                if self.waiting_resumes().is_empty() {
                    return None;
                }
                return Some(WorkspaceAction::ResumeAgents);
            }
        };

        Some(WorkspaceAction::Tab(tab))
    }

    /// Opening the find bar for the focused pane.
    ///
    /// Whether it may actually open — the pane must have a shell to search —
    /// and over which screen is decided in [`Self::apply_find`], which has
    /// the snapshot this does not.
    fn find_open_action(&self) -> Option<WorkspaceAction> {
        let pane = self.tabs.focused_pane_id()?;
        Some(WorkspaceAction::Find {
            pane,
            action: FindAction::Open,
        })
    }

    /// What a keystroke means to the search box, if it means anything.
    ///
    /// Two keys, both unmodified, and neither of them is a chord: every other
    /// key typed while the box has the keyboard is the box's own and is left
    /// to it. Escape and Enter are taken away from it because both end with
    /// the keyboard somewhere else, which is a thing an element cannot do.
    fn search_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !keystroke.modifiers.is_empty() {
            return None;
        }

        let action = match keystroke.key.as_str() {
            "escape" => SearchAction::Dismiss,
            "enter" => SearchAction::Accept,
            _ => return None,
        };
        Some(action.into())
    }

    /// What a keystroke means to the menu a tab opens, if it means anything.
    ///
    /// The two keys its buttons are: Escape is Cancel — back to the list from
    /// either face that left it, and out of the menu from the list itself, so
    /// one key always undoes one step — and Enter is whichever button that
    /// face leads with: Create in the creator, Remove in the confirmation.
    /// Unmodified only, like the panel's, because a chord is a window command
    /// wherever the pointer is.
    ///
    /// Enter stops at the *second* question. Once git has refused over local
    /// work the button becomes "Remove anyway", and a person who pressed Enter
    /// and was answered with a warning would throw away the very work it warns
    /// about by repeating the press. That one stays a click.
    /// What a keystroke means to the menu on a block.
    ///
    /// One key and one meaning: Escape takes it down. There is no Enter,
    /// because there is no row a menu of things to do could lead with — every
    /// entry here changes something, and a default that copied or scrolled on
    /// a key nobody aimed would be a menu that acts on being dismissed.
    fn block_menu_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !self.block_menu.is_open() || !keystroke.modifiers.is_empty() {
            return None;
        }
        (keystroke.key == "escape").then(|| BlockAction::CloseMenu.into())
    }

    fn tab_menu_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !keystroke.modifiers.is_empty() {
            return None;
        }

        // Escape is one step back, and there are two steps to be at: the
        // submenu takes it first and leaves the menu that opened it standing,
        // which is the arrangement inside the worktree menu already — Escape
        // walks Creating and Removing back to Listing before it closes
        // anything. A person who opened a context menu, opened its submenu and
        // changed their mind presses it twice, and each press undoes exactly
        // the gesture that came before it.
        if !self.tab_menu.is_open() {
            if !self.tab_context_menu.is_open() {
                return None;
            }
            // The menu itself can be walked. Not while a plugin's surface is
            // up: the rename entry claims Enter and Escape through one, and
            // its arrows belong to the field it turned the row into — a
            // selection that moved under somebody editing a name would be the
            // menu answering a key aimed at a caret.
            if self.host.a_surface_is_up() {
                return (keystroke.key == "escape").then_some(TabMenuAction::Close.into());
            }
            let action = match keystroke.key.as_str() {
                // The explanation is the other step to be at, and it has no
                // rows of its own to walk: Escape takes it down, and the
                // arrows keep walking the menu under it.
                "escape" if self.tab_context_menu.explaining => TabMenuAction::ToggleExplanation,
                "escape" => TabMenuAction::Close,
                "up" => TabMenuAction::MoveSelection(-1),
                "down" => TabMenuAction::MoveSelection(1),
                "enter" => TabMenuAction::RunSelected,
                _ => return None,
            };
            return Some(action.into());
        }

        let action = match (keystroke.key.as_str(), self.tab_menu.mode) {
            ("escape", WorktreeMode::Listing) => WorktreeAction::CloseMenu,
            ("escape", _) => WorktreeAction::Cancel,
            // The list is the one mode with rows to walk. Enter opens the one
            // the keyboard is on, and Delete offers to remove it — which is
            // the pair every list of things in a desktop application answers
            // to, and the two gestures the × and the row's own press were the
            // only way to reach.
            ("up", WorktreeMode::Listing) => WorktreeAction::MoveSelection(-1),
            ("down", WorktreeMode::Listing) => WorktreeAction::MoveSelection(1),
            ("enter", WorktreeMode::Listing) => WorktreeAction::ShowSelected,
            ("delete" | "backspace", WorktreeMode::Listing) => WorktreeAction::AskRemoveSelected,
            // "New worktree…" is the row under the list, and `n` is what it
            // would be called for. Free here because the list has no field: in
            // Creating it is a letter in a branch name, and this arm is not
            // reached there.
            ("n", WorktreeMode::Listing) => WorktreeAction::StartCreating,
            // Create from either field, and never Start: Enter ends a
            // sentence typed into the prompt, and that is not the moment
            // somebody chose to run a line they have not read.
            ("enter", WorktreeMode::Creating) => WorktreeAction::Create,
            // The creator's lists, one in each half: the arrows walk the one
            // in the half with the keyboard. The field would spend these two
            // on jumping its caret to an end, which Home and End still do,
            // and every letter stays the field's.
            ("up" | "down", WorktreeMode::Creating) => {
                let by = if keystroke.key == "up" { -1 } else { 1 };
                match self.tab_menu.field {
                    CreatorField::Agent => WorktreeAction::MoveAgent(by),
                    CreatorField::Branch => WorktreeAction::MoveBase(by),
                }
            }
            // To the other half, where there are agents to make one. Where
            // there are none, Tab is the name field's own, as it always was.
            ("tab", WorktreeMode::Creating) if !self.tab_menu.agents.is_empty() => {
                WorktreeAction::SwitchField
            }
            ("enter", WorktreeMode::Removing { refused: false, .. }) => {
                WorktreeAction::Remove { force: false }
            }
            // No `refused` to check, because a sweep never forces: the button
            // this key is standing in for removes what git lets go and leaves
            // the rest, whether it is pressed once or twice.
            ("enter", WorktreeMode::Tidying) => WorktreeAction::Tidy,
            // Each proved again before it goes, so the press is the same
            // kind of answer the sweep's is: one question, asked once.
            ("enter", WorktreeMode::Pruning) => WorktreeAction::DeleteLanded,
            ("enter", WorktreeMode::Finishing { discard: false, .. }) => WorktreeAction::Finish,
            // Discard's first question leads to its second, which names what
            // goes — and that one stays a click, for the reason "Remove
            // anyway" does.
            (
                "enter",
                WorktreeMode::Finishing {
                    discard: true,
                    losing: false,
                },
            ) => WorktreeAction::ReviewDiscard,
            _ => return None,
        };
        Some(action.into())
    }

    /// What a keystroke means to the Themes panel, if it means anything.
    ///
    /// Only unmodified keys, and only the four the panel actually uses: a
    /// chord is a window command wherever the pointer is, and swallowing one
    /// here would make `cmd/ctrl-t` stop opening a tab while a panel happened
    /// to be showing.
    fn panel_action_for(&self, keystroke: &Keystroke) -> Option<WorkspaceAction> {
        if !keystroke.modifiers.is_empty() {
            return None;
        }

        let action = match keystroke.key.as_str() {
            "up" => ThemeAction::MoveSelection(-1),
            "down" => ThemeAction::MoveSelection(1),
            // Enter and Escape both close it. Nothing is uncommitted — moving
            // the selection has already applied and saved, as it does in Warp
            // — so "confirm" and "dismiss" are the same gesture with two keys,
            // and the creator's Escape is the one that puts something back.
            "enter" | "escape" => ThemeAction::ClosePanel,
            _ => return None,
        };
        Some(WorkspaceAction::Theme(action))
    }

    pub(super) fn menu(&self) -> &MenuState {
        &self.menu
    }

    pub(super) fn new_tab_state(&self) -> MouseStateHandle {
        self.new_tab.clone()
    }

    pub(super) fn panel_ground_state(&self) -> MouseStateHandle {
        self.panel_ground.clone()
    }

    pub(super) fn interaction(&self, id: PaneId) -> Option<&PaneInteraction> {
        self.interactions.get(&id)
    }

    /// What the mouse is doing to one tab's chrome in the panel.
    pub(super) fn tab_chrome(&self, id: TabId) -> Option<&TabInteraction> {
        self.tab_chrome.get(&id)
    }

    /// The same, for one group's heading and the box around its members.
    pub(super) fn group_chrome(&self, id: GroupId) -> Option<&GroupInteraction> {
        self.group_chrome.get(&id)
    }

    /// The panel's drag: what is being carried, and where the rows are.
    pub(super) fn panel_drag(&self) -> PanelDrag {
        self.panel_drag.clone()
    }

    /// Whether this row should be showing its detail card.
    ///
    /// Never while the options menu is up. Warp tears its sidecar down when
    /// the row's tab opens a menu, and here it also keeps an invariant the
    /// overlay layers depend on: the menu and a row's card are both anchored
    /// overlays, so whichever is added last covers the other. The menu is
    /// added to the ground *under* the list, after the list itself, so it
    /// wins — but only for a card the same frame builds. Leaving a card armed
    /// and letting it come back on some later frame would put it over the
    /// menu's own modal underlay, and the press that should dismiss the menu
    /// would be swallowed by the card instead.
    pub(super) fn shows_details_for(&self, pane: PaneId) -> bool {
        self.options.show_details_on_hover
            && !self.a_popup_is_open()
            // Never while a row is being carried. The carried row is under the
            // pointer for the whole gesture, so its own card would be up for
            // all of it — a 320px panel travelling beside the hand, over the
            // rows the drag is aiming at. Warp hides a row's action buttons
            // for the duration for the same reason.
            && self.panel_drag.carrying().is_none()
            && self.hovered_row == Some(pane)
    }

    /// The home directory every row abbreviates its path against.
    pub(crate) fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    /// The terminal running in a pane, and the grid it is showing.
    ///
    /// Both or neither: an element that had a handle and no snapshot would have
    /// nothing to paint, and one that had a snapshot and no handle could not
    /// resize the pty it was measuring.
    pub(crate) fn terminal(
        &self,
        pane: PaneId,
        app: &AppContext,
    ) -> Option<(TerminalHandle, Arc<Snapshot>)> {
        let terminals = self.terminals.as_ref(app);
        Some((terminals.handle(pane)?, terminals.snapshot(pane)?))
    }

    /// Why a pane has no terminal, when the attempt failed rather than never
    /// having been made.
    pub fn terminal_failure<'a>(&self, pane: PaneId, app: &'a AppContext) -> Option<&'a str> {
        self.terminals.as_ref(app).failure(pane)
    }

    /// What is known about the repository a session sits in.
    ///
    /// A map lookup on a model the background pool fills in. Nothing on the
    /// render path walks a directory tree or spawns `git`.
    pub(super) fn git_facts<'a>(
        &self,
        session: &AgentSession,
        app: &'a AppContext,
    ) -> Option<&'a GitFacts> {
        self.git
            .as_ref(app)
            .facts(session.working_directory.as_deref()?)
    }

    /// Where the focused pane is and what git says about it, for a plugin
    /// that was allowed to ask.
    ///
    /// The *focused* pane, which is the one a chip beside the prompt is about
    /// and the one `Capability::ReadWorkingDirectory` names. Both halves are
    /// map lookups — the directory is what the shell last reported with OSC 7
    /// and the facts are what the background gather left behind — so this is
    /// as cheap to answer as it is to draw.
    pub(crate) fn focused_facts(&self, app: &AppContext) -> (Option<PathBuf>, Option<GitFacts>) {
        let Some(tab) = self.tabs.active() else {
            return (None, None);
        };
        let Some(pane) = tab.panes().focused() else {
            return (None, None);
        };
        let directory = pane.session().working_directory.clone();
        let facts = self.git_facts(pane.session(), app).cloned();
        (directory, facts)
    }

    /// Types a line into the focused pane's shell and runs it.
    ///
    /// Exactly what pressing Enter on a composed line does — the same
    /// [`TerminalModel::submit`](crate::terminal_model::TerminalHandle::submit)
    /// — because it has to be: `cd` belongs to the shell, and a line that took
    /// any other route would be a line the shell's own aliases, hooks and
    /// history never saw.
    ///
    /// Answers whether it reached a pty. A pane with no shell in it is a
    /// `false` rather than a panic, which is the state a pane whose shell has
    /// exited is in.
    pub(crate) fn type_into_focused_pane(&self, line: &str, app: &AppContext) -> bool {
        let Some(pane) = self.tabs.focused_pane_id() else {
            return false;
        };
        let Some((handle, _)) = self.terminal(pane, app) else {
            return false;
        };
        handle.submit(line)
    }

    /// The tab `offset` slots away from the active one, wrapping at both ends.
    fn neighbour(&self, offset: isize) -> Option<TabId> {
        let count = self.tabs.len() as isize;
        let index = self.tabs.index_of(self.tabs.active_id())? as isize;
        let wrapped = (index + offset).rem_euclid(count) as usize;
        self.tabs.iter().nth(wrapped).map(Tab::id)
    }

    fn sync_interactions(&mut self) {
        let tabs: Vec<TabId> = self.tabs.iter().map(Tab::id).collect();
        for id in &tabs {
            self.tab_chrome.entry(*id).or_default();
        }
        // A closed tab's entry would otherwise outlive it, and the next tab to
        // reuse nothing at all would still be paying for the map.
        self.tab_chrome.retain(|id, _| tabs.contains(id));

        let groups: Vec<GroupId> = self.tabs.groups().map(TabGroup::id).collect();
        for id in &groups {
            self.group_chrome.entry(*id).or_default();
        }
        self.group_chrome.retain(|id, _| groups.contains(id));

        // A drag whose subject has gone is a drag with nothing to drop. It
        // happens for one reason and it is a real one: an agent's tab can
        // close while somebody is holding it, and a gesture left running would
        // draw a line for a row nobody can see and then dispatch a move that
        // resolves to nothing.
        let carried_is_gone = match self.panel_drag.carrying() {
            Some(Carried::Tab(tab)) => !tabs.contains(&tab),
            Some(Carried::Group(group)) => !groups.contains(&group),
            None => false,
        };
        if carried_is_gone {
            self.panel_drag.cancel();
        }

        let open: Vec<PaneId> = self.tabs.panes().map(|(_, pane)| pane.id()).collect();

        for id in &open {
            self.interactions
                .entry(*id)
                .or_insert_with(|| PaneInteraction {
                    chip: MouseStateHandle::default(),
                    close: MouseStateHandle::default(),
                    pull_request: MouseStateHandle::default(),
                    body: MouseStateHandle::default(),
                    selection: PaneSelection::new(),
                    find: PaneFind::new(),
                    links: PaneLink::new(),
                    blocks: PaneBlocks::new(),
                    composition: PaneComposition::new(),
                });
            // Not `or_default`: a pane's field opens with this person's own
            // shell history behind it, which is what the Up key reaches and
            // what the suggestion after the caret is made of.
            let directory = self
                .tabs
                .pane(*id)
                .and_then(|pane| pane.session().working_directory.clone());
            self.inputs.entry(*id).or_insert_with(|| {
                let input = TextInput::for_pane();
                input.set_directory(directory);
                input
            });
        }
        self.interactions.retain(|id, _| open.contains(id));
        // A line waiting for a prompt in a pane that closed first waits for
        // nothing.
        self.first_lines.retain(|id, _| open.contains(id));
        self.connections.keep_only(&open);
        self.cleared_exits.retain(|id, _| open.contains(id));
        self.resume_offers.retain(|id, _| open.contains(id));
        // A closed pane's half-written command line goes with it. Keeping it
        // would mean a later pane inheriting somebody else's history the first
        // time an id was reused.
        self.inputs.retain(|id, input| {
            // The element tree that drew this field is still holding a clone
            // of it, and a keystroke queued behind the close would land in an
            // editor nothing can draw or read back — and Enter would write the
            // line to a shell that has already ended. Taking the keyboard away
            // is what the tree cannot work out for itself.
            let open = open.contains(id);
            if !open {
                input.set_has_keys(false);
            }
            open
        });
        // A menu is open *on a tab*, and nothing else clears it when that tab
        // goes: `tab_menu.tab` is the open flag, so a tab closed under an open
        // menu leaves a popup nothing can dismiss — and with it a window where
        // `a_popup_is_open` is true forever, which is a window where no pane
        // ever gets the keyboard again. This is the same reaping the line
        // below does for a hover card anchored to a row that no longer paints.
        if self
            .tab_menu
            .tab
            .is_some_and(|tab| self.tabs.get(tab).is_none())
        {
            self.tab_menu.tab = None;
            self.tab_menu.mode = super::tab_menu::Mode::Listing;
            self.tab_menu.contents = Contents::Reading;
            self.tab_menu.problem = None;
            self.tab_menu.working = false;
            self.tab_menu.forget_hover_state();
        }
        // And the same again for the menu that now holds that one. What it is
        // open on is a *pane*, which can go without its tab going — a split
        // closed under its own menu — so the pane is what is checked here.
        if self
            .tab_context_menu
            .pane
            .is_some_and(|pane| self.tabs.pane(pane).is_none())
        {
            self.tab_context_menu.tab = None;
            self.tab_context_menu.pane = None;
            self.tab_context_menu.forget_hover_state();
        }

        self.sync_input_keys();

        // The query lives exactly as long as the section it filters. Which
        // page the rail has selected deliberately outlives it — coming back to
        // the settings comes back to where you were — but a filter must not: a
        // settings page that came back showing four rows out of thirty would
        // read as broken rather than as filtered, and the box that explains
        // why is at the top of a rail somebody has to look at.
        if self.section.is_none() {
            self.clear_fields();
        }

        // A row that has gone cannot receive the hover-out that would clear
        // this, and a card anchored to a row that no longer paints would hang
        // in the frame with nothing under it.
        if self
            .hovered_row
            .is_some_and(|hovered| !open.contains(&hovered))
        {
            self.hovered_row = None;
        }
    }

    /// The pane typing goes to, when it goes to one: the focused pane, unless
    /// something else in the window has taken the keyboard from it.
    ///
    /// What [`Self::sync_input_keys`] tells the composers, and what the frame
    /// asks before an input method composes into a program instead of into a
    /// composer, so the two cannot disagree about where a word goes. A
    /// plugin's field counts as of the last sync, which is when the fields
    /// are told whether they have the keyboard.
    pub(super) fn pane_with_keys(&self) -> Option<PaneId> {
        self.pane_with_keys_given(self.host.a_field_has_keys())
    }

    /// [`Self::pane_with_keys`], given whether a plugin's field has the
    /// keyboard. See [`Self::sync_input_keys`] for why each of the others
    /// takes it.
    fn pane_with_keys_given(&self, a_field_has_keys: bool) -> Option<PaneId> {
        (!self.a_popup_is_open()
            && !self.panel.open
            && !self.host.a_surface_is_up()
            && !self.search_takes_keys()
            && !self.find_takes_keys()
            && !a_field_has_keys
            && !self.changes_takes_keys()
            && !self.column_takes_keys())
        .then(|| self.tabs.focused_pane_id())
        .flatten()
    }

    /// Tells every field whether the keyboard is its.
    ///
    /// Called wherever focus could have moved — a pane focused, closed or
    /// split, a tab selected, the modal menu opened — because the element that
    /// asks is a frame behind: it was built before whatever moved the focus,
    /// and by the time a keystroke reaches it, what it was told is history.
    ///
    /// Reachable from a plugin, because a plugin's surface going up or down is
    /// one of the things that moves the focus and nothing else would say so.
    pub fn sync_input_keys(&self) {
        // First, because everything below asks whether a surface is up, and a
        // plugin's surface drawn inside a popup that has closed is not —
        // whatever its plugin last said, and whichever path closed the popup.
        // See `Host::claim_surface_inside`.
        self.host.take_strays_down(self);
        // The menu is modal and the Themes panel owns the arrow keys, so
        // neither leaves the keyboard with a pane.
        // A plugin's surface counts exactly as an open menu does: while a
        // palette is up nothing under it is typing into a shell.
        // The search box counts exactly as an open menu does, and for the same
        // reason: while a person is typing into it they are not typing into a
        // shell. It is the only one of these that is on screen *beside* a pane
        // rather than over it, which is why it is a wish that has to be
        // granted rather than a surface that is simply up.
        //
        // A plugin's own field counts the same way, and asking the host is
        // what this line used to do by *naming* every field in the window that
        // was not a pane's. There were two of them and neither was a
        // plugin's — which was the last thing a plugin could not do that a
        // built-in could: it could put a popup on screen, draw a box in it and
        // claim Escape, and still have nowhere for a keystroke to land.
        let a_field_has_keys = self.host.sync_fields(self);
        // A pane\'s own find bar counts exactly as the search box does: while
        // a person is typing a query into it they are not typing into the
        // shell under it. It is over the focused pane, so it competes only
        // with that pane\'s composer.
        let find_has_keys = self.find_takes_keys();
        // The Changes column's comment field counts as the search box does,
        // and for its reason: it is beside the pane, and a person typing a
        // comment about an agent's work is not typing to the agent.
        let comment_has_keys = self.changes_takes_keys();
        self.changes.set_draft_keys(comment_has_keys);
        // The column's rows count the same way: a person who put the
        // keyboard there is not typing into a pane or a section's field.
        let column_has_keys = self.column_takes_keys();
        let listening = self.pane_with_keys_given(a_field_has_keys);
        for (id, input) in &self.inputs {
            input.set_has_keys(Some(*id) == listening);
        }
        // A composition belongs to the keyboard as well, and goes with it: one
        // left in a pane the focus has moved away from — another pane, another
        // tab, a menu, a box beside it — would be drawn again the next time
        // that pane had the keys, over whatever its program had drawn since.
        // So does one in a pane a section of the sidebar has replaced: the
        // pane is not drawn, so it hears nothing an input method says while
        // the section is up, and the word it was drawing is gone by the time
        // the tabs come back. Whether the pane that does have them composes
        // into its program or into its composer is the frame's to say: see
        // `body::contents`.
        let composing = listening.filter(|_| self.showing_section().is_none());
        for (id, interaction) in &self.interactions {
            if Some(*id) != composing {
                interaction.composition.listen(false);
            }
        }
        // The find field of the focused pane, and no other: a background
        // pane\'s bar left open holds no keys, so a person switching to it
        // finds it drawn but quiet until they click into it.
        let find_listening = find_has_keys.then(|| self.tabs.focused_pane_id()).flatten();
        for (id, interaction) in &self.interactions {
            interaction
                .find
                .input()
                .set_has_keys(Some(*id) == find_listening);
        }

        // The settings page's search box, which is the one field that is not a
        // pane's. It has the keyboard whenever the focused pane is the page it
        // is part of, which is Warp's rule — there the search field is what
        // the settings pane focuses when it opens — and it is the only rule
        // available: there is nothing else on that page that takes a key, so
        // "focus is somewhere else on the page" is not a state that exists.
        //
        // Note which question this asks. `listening` is the *focused* pane,
        // and the settings page draws no field of its own through `inputs`, so
        // the two never both have the keyboard.
        // The panel's own box, which is not one of the section fields below:
        // see `search_takes_keys` for why it is asked a different question.
        self.panel_search
            .input()
            .set_has_keys(self.search_takes_keys());

        // A section's fields take the keyboard while that section is showing,
        // which is also when no pane is: the sidebar's sections replace the
        // panes rather than sitting beside them. Exactly one of them is being
        // typed into — see `field_with_keys`.
        // Unless a comment is being typed in the Changes column, which is
        // drawn beside every section and is the field a person last put the
        // keyboard in.
        let showing = self.section.clone();
        let focused = self.field_with_keys();
        for (section, name, input) in self.fields.borrow().iter() {
            input.set_has_keys(
                showing.as_deref() == Some(section.as_str())
                    && focused.as_deref() == Some(name)
                    && !comment_has_keys
                    && !column_has_keys,
            );
        }
    }

    /// Tells the git model which directories the strip is showing, and which
    /// of them are on screen.
    fn sync_git(&mut self, ctx: &mut ViewContext<Self>) {
        let directories: Vec<PathBuf> = self
            .tabs
            .panes()
            .filter_map(|(_, pane)| pane.session().working_directory.clone())
            .collect();
        let in_sight = self.directories_in_sight();
        self.git.update(ctx, |model, ctx| {
            model.track(directories, ctx);
            model.set_in_sight(in_sight);
        });
    }

    /// The directories of the panes a person can see the facts of: the
    /// active tab's, and every pane whose row in the tab list was inside the
    /// list's viewport on the last frame.
    ///
    /// As of the last change to the strip, which is when this is asked: a
    /// scroll of the list does not ask it again. It only decides which rows a
    /// cycle reads first, and a row scrolled into view is read by the same
    /// cycle a moment later.
    fn directories_in_sight(&self) -> Vec<PathBuf> {
        let mut panes: Vec<&Pane> = self
            .tabs
            .active()
            .map(|tab| tab.panes().iter().collect())
            .unwrap_or_default();
        // Drawn exactly when `render` builds the tab list; otherwise its rows
        // are where some earlier frame left them.
        if self.showing_section().is_none() && self.tabs_panel_is_showing() {
            let scroll = self.panel_scroll.lock();
            let (top, bottom) = (scroll.offset(), scroll.offset() + scroll.viewport());
            panes.extend(self.tabs.panes().map(|(_, pane)| pane).filter(|pane| {
                self.panel_rows
                    .get(pane.id())
                    .is_some_and(|row| row.top < bottom && row.top + row.height > top)
            }));
        }
        panes
            .into_iter()
            .filter_map(|pane| pane.session().working_directory.clone())
            .collect()
    }

    /// Opens a shell for every pane that has none, and ends the ones whose
    /// panes have gone.
    ///
    /// Called from [`Self::apply`] like [`Self::sync_git`], so that "a pane
    /// exists" and "a shell is running in it" are one statement rather than two
    /// that can disagree. Before [`Self::start_terminals`] it opens nothing.
    ///
    /// And starts in place the shells of the active tab that are still
    /// queued behind a restore's, for a tab switched to before its turn came:
    /// the next frame draws it, and a pane with no shell takes no keys. See
    /// [`TerminalModel::open_shown`].
    fn sync_terminals(&mut self, ctx: &mut ViewContext<Self>) {
        self.estimate_unmeasured_panes(ctx);
        let panes = self.open_panes();
        let shown = self.active_pane_ids();
        self.terminals.update(ctx, |model, ctx| {
            model.sync(&panes, ctx);
            model.open_shown(&shown, ctx);
        });
    }

    /// Gives every pane no layout has measured the grid the layout would
    /// give it, so that its shell opens at that rather than at eighty by
    /// twenty-four.
    ///
    /// A layout measures the active tab's panes and nothing else. The panes
    /// behind it at startup, and the pane a split just made — whose first
    /// layout comes a frame after the split, and whose shell opens now — are
    /// worked out from the box the active tab's panes share and the tab's own
    /// weights: see `body::estimated_grid`. Nothing before the first frame,
    /// since there is no box yet; those shells wait for it, see
    /// [`Self::expect_terminals`].
    fn estimate_unmeasured_panes(&self, ctx: &mut ViewContext<Self>) {
        let measured = self.terminals.as_ref(ctx).measured();
        let Some(body) = measured.body() else {
            return;
        };
        for tab in self.tabs.iter() {
            let group = tab.panes();
            for pane in group.iter() {
                if measured.get(pane.id()).is_some() {
                    continue;
                }
                if let Some(grid) =
                    super::body::estimated_grid(body, group, pane.id(), self.cell_font())
                {
                    measured.record(pane.id(), grid);
                }
            }
        }
    }

    /// The open panes that want a shell, and where each of them is working.
    fn open_panes(&self) -> Vec<(PaneId, Option<PathBuf>)> {
        self.tabs
            .panes()
            .map(|(_, pane)| (pane.id(), pane.session().working_directory.clone()))
            .collect()
    }

    /// The panes of the active tab, which the next frame draws.
    fn active_pane_ids(&self) -> Vec<PaneId> {
        self.tabs
            .active()
            .map(|tab| tab.panes().iter().map(Pane::id).collect())
            .unwrap_or_default()
    }

    /// Applies one option, or opens and closes the menu.
    fn apply_option(&mut self, action: OptionsAction, ctx: &mut ViewContext<Self>) {
        let mut options = self.options;
        // Choosing an option is a real choice even when it names the value
        // already on screen, which is the one case `set_options` cannot see:
        // `--density expanded` followed by a click on "Expanded" changes no
        // value, and without this the file would go on saying Compact.
        let chosen = Overridden {
            density: matches!(action, OptionsAction::SetDensity(_)),
            granularity: matches!(action, OptionsAction::SetGranularity(_)),
        };

        match action {
            OptionsAction::TogglePopup => {
                // Never open where nothing would draw it. The popup hangs off
                // the empty space under the tab list, so a section covering
                // the list leaves it invisible and modal — `show_section`
                // closes it for exactly that reason, and this is the same
                // rule asked before it opens rather than after.
                if !self.menu.open && self.section.is_some() {
                    return;
                }
                self.menu.open = !self.menu.open;
                // The menu freezes the window under it, so a row that was
                // hovered when it opened would never see its hover-out and
                // would keep a card on screen behind the menu.
                if self.menu.open {
                    self.hovered_row = None;
                    self.pointer_row = None;
                }
                // The menu is modal: while it is up the field takes nothing.
                self.sync_input_keys();
                ctx.notify();
                return;
            }
            OptionsAction::SetGranularity(granularity) => options.granularity = granularity,
            OptionsAction::SetDensity(density) => options.density = density,
            OptionsAction::SetPrimaryInfo(primary_info) => options.primary_info = primary_info,
            OptionsAction::SetSubtitle(subtitle) => options.subtitle = subtitle,
            OptionsAction::ToggleShowPrLink => options.show_pr_link = !options.show_pr_link,
            OptionsAction::ToggleShowDiffStats => {
                options.show_diff_stats = !options.show_diff_stats;
            }
            OptionsAction::ToggleShowDetailsOnHover => {
                options.show_details_on_hover = !options.show_details_on_hover;
            }
            OptionsAction::ToggleShowTabNumbers => {
                options.show_tab_numbers = !options.show_tab_numbers;
            }
            OptionsAction::ToggleSortByActivity => {
                options.sort_by_activity = !options.sort_by_activity;
            }
            OptionsAction::SetStatusMarks(marks) => options.status_marks = marks,
        }

        if self.overridden.clear(chosen) && options == self.options {
            // `set_options` would return before writing anything, and the
            // choice would be lost. One save, here, and nothing repaints
            // because nothing on screen moved.
            //
            // Through [`Self::persisted`] like every other write, and for the
            // same reason: `clear` above ended the override on the option that
            // was just chosen, and every *other* command-line override is
            // still in force. Writing `options` verbatim would adopt those
            // into the file, permanently — the flag stays set, so every later
            // save reads the poisoned value back out and writes it again.
            self.settings.set_tab_options(self.persisted());
            self.save_settings(ctx);
            return;
        }

        // Deliberately not closing the menu. Warp's popup is a persistent
        // preferences panel — change the title field, turn two chips off, and
        // only then click away.
        self.set_options(options, ctx);
    }

    /// Empties the panel's search box and gives the keyboard back.
    ///
    /// What [`SearchAction::Dismiss`] does, reached from the other direction:
    /// there, a person said they were finished; here, they did something that
    /// says it. Silent when there was no search on, so the ordinary business
    /// of the strip costs nothing and asks for no frame of its own — the
    /// action that called this is about to ask for one.
    fn stop_searching(&mut self) {
        if !self.panel_search.is_focused() && self.panel_search.is_empty() {
            return;
        }
        self.panel_search.clear();
        self.panel_search.set_focused(false);
        self.sync_input_keys();
    }

    /// Moves the keyboard into the panel's search box, or out of it.
    ///
    /// Both ways out empty the box, and that is the rule the whole feature
    /// hangs on: the query lives for exactly as long as a person is looking
    /// for something. Nothing in here touches the strip's own state — the
    /// active tab, the focused pane — except the one `Select` that is the
    /// point of `Accept`.
    fn apply_search(&mut self, action: SearchAction, ctx: &mut ViewContext<Self>) {
        match action {
            SearchAction::Focus => {
                // The chord can arrive from another section, and the box is
                // not drawn there. Showing the tabs first is what makes one
                // press enough; from a click it is already true and
                // `show_section` returns having done nothing.
                self.show_section(None, ctx);
                // And from behind a hidden panel, where the box is not drawn
                // either. Asking to search the tabs is asking to see them,
                // so the panel comes back — and stays back, because a column
                // that vanished again on Escape would be one the person had
                // to keep finding. In a window too narrow to dock it, it
                // comes back over the work instead, and the setting is left
                // for the wide window it is about.
                if self.tabs_panel_folds() {
                    self.set_tabs_drawer_open(true, ctx);
                } else {
                    self.set_tabs_panel_shown(true, ctx);
                }
                self.panel_search.set_focused(true);
                self.changes.focus_draft(false);
            }
            SearchAction::Dismiss => {
                self.panel_search.clear();
                self.panel_search.set_focused(false);
            }
            SearchAction::Accept => {
                // Read before the box is emptied, because emptying it is what
                // decides there is no match at all.
                let chosen = tabs_panel::search::first_match(self, ctx);
                self.panel_search.clear();
                self.panel_search.set_focused(false);
                if let Some(tab) = chosen {
                    // Through the ordinary path, so Enter on a match is the
                    // click on that row it is meant to stand in for — the same
                    // scroll, the same focus, the same save.
                    self.apply(TabAction::Select(tab), ctx);
                }
            }
        }

        self.sync_input_keys();
        ctx.notify();
    }

    /// Switches the page the rail has selected, or does one of the few things
    /// only the settings page can do.
    ///
    /// Showing and leaving are not here: those are
    /// [`WorkspaceAction::ShowSection`], because the settings are a section of
    /// the sidebar. Every other control on the page dispatches an
    /// [`OptionsAction`] and lands in [`Self::apply_option`] beside the options
    /// menu's clicks, which is why this handles a handful of actions rather
    /// than all fifteen.
    fn apply_settings(&mut self, action: SettingsAction, ctx: &mut ViewContext<Self>) {
        match action {
            SettingsAction::Key(key) => self.settings_key(key, ctx),
            SettingsAction::SearchEdited => {
                // The query decides what the rows and the controls are.
                let Some(focus) = self.section_focus() else {
                    return;
                };
                focus.changed();
                if focus.place() != Place::Search {
                    focus.put(Place::Search);
                    ctx.notify();
                }
            }
            SettingsAction::Select(page) => {
                let key = self.host.settings_page_key(page).map(str::to_owned);
                if self.page.page == key {
                    return;
                }
                // A click on the rail while the keyboard was on a control of
                // the page being left: the controls it could go to are not
                // the ones it was among, so it goes back to the box, where it
                // was before it was moved. The rail's own arrows keep it on
                // the rail.
                if self.page.focus.place() == Place::Control {
                    self.page.focus.put(Place::Search);
                }
                self.page.focus.changed();
                // The row being recorded for is on the page being left, and a
                // recorder that outlived it would go on holding the keyboard
                // with nothing on screen to say so.
                self.recording.borrow_mut().take();
                self.page.page = key;
                // The fields belong to the page that drew them, and the next
                // page may have none at all.
                // A page is a different set of controls at a different set of
                // positions. Both of the things that survive a section change
                // would otherwise be wrong: the scroll offset belongs to the
                // page that was showing, and every control the pointer was
                // over is about to stop existing without a hover-out.
                self.page.scroll.lock().scroll_to_top();
                self.page.forget_hover_state();
                // The Agents page asks the agents what they have when it is
                // shown, and at no other time.
                self.agents_page_shown(ctx);
                ctx.notify();
            }
            SettingsAction::FocusField(field) => {
                let Some(index) = field else {
                    return;
                };
                self.focus_field(index);
                // And leaving whatever on the page the keyboard was on: a
                // press in the box is a person who means to type.
                if let Some(focus) = self.section_focus() {
                    focus.put(Place::Search);
                }
                // A press on a field is a person leaving the comment field in
                // the Changes column beside it, whose words stay.
                self.changes.focus_draft(false);
                self.sync_input_keys();
                ctx.notify();
            }
            SettingsAction::ToggleProse(id) => {
                self.page.prose.toggle(id);
                ctx.notify();
            }
            SettingsAction::CopyText(id) => {
                if self.page.prose.copy(id, &self.clipboard) {
                    ctx.notify();
                }
            }
            SettingsAction::ResetTabOptions => {
                // Through `set_options` like every other write, so the reset
                // ends the command line's overrides exactly as clicking each
                // control by hand would.
                self.set_options(TabOptions::default(), ctx);
            }
            SettingsAction::SetFontSize(size) => self.set_font_size(size, ctx),
            SettingsAction::ToggleFollowSystemTheme => {
                let follow = !self.general().use_system_theme;
                self.set_follow_system_theme(follow, ctx);
            }
            SettingsAction::SetTabKey(tab_key) => {
                let mut general = self.general();
                general.tab_key = tab_key;
                self.set_general(general, ctx);
            }
            SettingsAction::SetOptionAsMeta(option_as_meta) => {
                let mut general = self.general();
                general.option_as_meta = option_as_meta;
                self.set_general(general, ctx);
            }
            SettingsAction::SetMotion(motion) => {
                let mut general = self.general();
                general.motion = motion;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleLoginShell => {
                let mut general = self.general();
                general.login_shell = !general.login_shell;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleAudibleBell => {
                let mut general = self.general();
                general.audible_bell = !general.audible_bell;
                let on = general.audible_bell;
                self.set_general(general, ctx);
                // Played once on the click, so the person hears what they
                // chose, the way the system's own alert-sound picker does.
                if on {
                    self.sound_the_bell();
                }
            }
            SettingsAction::ToggleMiddleClickPaste => {
                let mut general = self.general();
                general.middle_click_paste = !general.middle_click_paste;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleTabsPanel => {
                // Folded, the press is about this window and not the
                // setting: it brings the tabs up over the work, or puts them
                // away, and the panel a wider window docks is left as the
                // person set it. The switch on the Appearance page sends the
                // same action, but from a section, where nothing folds — so
                // flipping the setting still flips the setting.
                if self.tabs_panel_folds() {
                    self.set_tabs_drawer_open(!self.tabs_drawer_open, ctx);
                } else {
                    let shown = !self.general().show_tabs_panel;
                    self.set_tabs_panel_shown(shown, ctx);
                }
            }
            SettingsAction::CloseTabsDrawer => self.set_tabs_drawer_open(false, ctx),
            SettingsAction::ToggleAskBeforeEnding => {
                let mut general = self.general();
                general.ask_before_ending_agents = !general.ask_before_ending_agents;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleAgentsAsk => {
                let mut general = self.general();
                general.answer_agents_from_crook = !general.answer_agents_from_crook;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleConnectHints => {
                let mut general = self.general();
                general.hint_to_connect_agents = !general.hint_to_connect_agents;
                self.set_general(general, ctx);
            }
            SettingsAction::ToggleNotification(occasion) => {
                let general = self.general().toggled(occasion);
                self.set_general(general, ctx);
            }
            SettingsAction::RecordBinding(id) => {
                let Some(command) = self.host.action_name(id).cloned() else {
                    return;
                };
                self.start_recording(command, ctx);
            }
            // The keystroke was written down where it was seen; what is left
            // is the frame that shows it.
            SettingsAction::RecordedKey => ctx.notify(),
            SettingsAction::StopRecording => {
                self.recording.borrow_mut().take();
                ctx.notify();
            }
            SettingsAction::KeepBinding => {
                let Some(recording) = self.recording.borrow_mut().take() else {
                    return;
                };
                // Enter with nothing pressed keeps nothing: the recorder
                // closes and the binding is the one it was.
                let save = self.keybindings.bind(recording.command(), recording.keys());
                self.save_keybindings(save, ctx);
                ctx.notify();
            }
            SettingsAction::UnbindCommand(id) => {
                let Some(command) = self.host.action_name(id).cloned() else {
                    return;
                };
                let save = self.keybindings.unbind(&command);
                self.save_keybindings(save, ctx);
                ctx.notify();
            }
            SettingsAction::ResetBinding(id) => {
                let Some(command) = self.host.action_name(id).cloned() else {
                    return;
                };
                let save = self.keybindings.reset(&command);
                self.save_keybindings(save, ctx);
                ctx.notify();
            }
            SettingsAction::ToggleRestoreSession => {
                let mut general = self.general();
                general.restore_session = !general.restore_session;
                self.set_general(general, ctx);
                // Turning it on writes the file now rather than at the next
                // tab action, so a person who switches it on and closes the
                // window gets what they asked for. A second ordinary window
                // takes the file first if the window keeping it has closed,
                // and otherwise writes nothing and says so instead. A
                // launcher's window, New window's included, writes nothing
                // and says nothing, as it never has.
                if general.restore_session {
                    self.keep_the_session_if_its_keeper_closed();
                }
                self.save_session(ctx);
                self.say_who_keeps_the_session(session_note::SAID_WHEN_TURNED_ON, ctx);
            }
            SettingsAction::ToggleOpenAtLogin => {
                let mut general = self.general();
                general.open_at_login = !general.open_at_login;
                let enabled = general.open_at_login;
                self.set_general(general, ctx);
                self.login_item_refused = None;
                // The setting is what the person asked for; the entry is the
                // system's, written on the pool — Windows' is a process — and
                // its answer handed back, so that a refusal puts the switch
                // on what the entry holds rather than leaving the row
                // claiming an entry that is not there. In the order they were
                // pressed: two presses are two tasks on a pool of several
                // workers, and an "on" that lands after the "off" pressed
                // after it would leave an entry the switch says is not there.
                let asked = self.login_entry.writes.ask();
                let entry = self.login_entry.clone();
                let apply = self.apply_login_item;
                let applying = ctx
                    .background()
                    .spawn(async move { entry.write_if_last(asked, enabled, apply) });
                ctx.spawn(applying, move |workspace, applied, ctx| {
                    workspace.adopt_login_item(asked, applied, ctx);
                })
                .detach();
            }
            SettingsAction::MakeDefaultTerminal => {
                if self.default_terminal != Some(false) {
                    return;
                }
                // Said at once, and asked again once it is done, so that a
                // refusal puts the button back rather than leaving the row
                // claiming what the system did not do.
                self.adopt_default_terminal(Some(true), ctx);
                if cfg!(test) {
                    return;
                }
                let making = ctx.background().spawn(async move {
                    if let Err(why) = crate::default_terminal::make_default() {
                        log::warn!("could not make Crook the default terminal: {why}");
                    }
                    crate::default_terminal::is_default()
                });
                ctx.spawn(making, |workspace, answer, ctx| {
                    workspace.adopt_default_terminal(answer, ctx);
                })
                .detach();
            }
        }
    }

    /// Sets the terminal's type size and re-measures every grid in the window.
    ///
    /// The size is a fact about the *font*, not about a pane, so the whole
    /// window changes at once — which is also why the ptys follow without
    /// anything here telling them: a pane's columns and rows are its box
    /// divided by a cell, so the next layout measures a different grid and
    /// `PaneSizer` reports it.
    ///
    /// A font that will not re-measure at the new size leaves the old one in
    /// place. That is a family whose metrics have gone — a font uninstalled
    /// mid-session — and the honest answer to it is the size that was working
    /// a moment ago rather than a window that stops drawing.
    pub fn set_font_size(&mut self, size: f32, ctx: &mut ViewContext<Self>) {
        let mut general = self.general();
        general.font_size = size;
        let size = general.font_size();
        if (self.cell_font.font_size() - size).abs() < f32::EPSILON {
            return;
        }

        match self.cell_font.resized(size) {
            Ok(font) => self.cell_font = font,
            Err(error) => {
                log::warn!("could not set the terminal font to {size}: {error:#}");
                return;
            }
        }
        // After the font, because the save is what makes the size outlive the
        // process and there is no point remembering one that could not be
        // applied.
        self.set_general(general, ctx);
    }

    /// Everything the Themes panel does.
    fn apply_theme_action(&mut self, action: ThemeAction, ctx: &mut ViewContext<Self>) {
        match action {
            ThemeAction::OpenPanel => {
                // Opening is also the moment to re-read the folder: a theme
                // dropped in while Crook was running is in the list.
                self.refresh_themes();
                if self.panel.open && self.panel.mode == Mode::Choosing {
                    // Already showing the list. Still worth the refresh above,
                    // and the selection below, but nothing else moves.
                    self.select_theme_in_force();
                    self.scroll_selection_into_view();
                    ctx.notify();
                    return;
                }
                // A creator that was up is *cancelled*, not abandoned: its
                // draft is painted on the window, and leaving it there would
                // mean a palette nobody chose, that nothing can name and no
                // file holds.
                self.cancel_draft();
                self.panel.open = true;
                // Warp's chooser opens on the theme you are in. A panel that
                // opened at the top of the list with the selection somewhere
                // else would move a person's theme the first time they pressed
                // Down.
                self.select_theme_in_force();
                self.scroll_selection_into_view();
                self.panel.forget_hover_state();
                self.sync_input_keys();
                self.watch_themes(ctx);
                ctx.notify();
            }
            ThemeAction::ClosePanel => {
                if !self.panel.open {
                    return;
                }
                // A creator left open is cancelled rather than kept: the draft
                // is on screen, and a panel that came back holding a theme
                // nobody had chosen would be applying it.
                self.cancel_draft();
                self.panel.open = false;
                self.panel.forget_hover_state();
                self.sync_input_keys();
                ctx.notify();
            }
            ThemeAction::Choose(index) => {
                let Some(name) = self.themes.get(index).map(|theme| theme.name.clone()) else {
                    log::error!("the themes panel asked for {index}, which is not in its list");
                    return;
                };
                self.panel.selected = index;
                self.set_theme(&name, ctx);
                // Clicking a row does not scroll, but arrowing onto one does,
                // and both go through here so the two cannot drift.
                self.scroll_selection_into_view();
                ctx.notify();
            }
            ThemeAction::MoveSelection(delta) => {
                // Not while the creator is up: the list is not on screen, and
                // a key that quietly chose and *saved* a theme behind it would
                // leave the settings file naming a theme the window is not in.
                if self.panel.mode == Mode::Creating || self.themes.is_empty() {
                    return;
                }
                let last = self.themes.len() as isize - 1;
                let next = (self.panel.selected as isize + delta).clamp(0, last) as usize;
                if next == self.panel.selected {
                    return;
                }
                self.apply_theme_action(ThemeAction::Choose(next), ctx);
            }
            ThemeAction::StartCreating => {
                // The theme *in force*, which is not always the saved one:
                // under `--theme` they differ, and cancelling back to the
                // saved one would change the window rather than restore it.
                self.theme_before_draft = Some(self.theme_name().to_owned());
                let draft = Draft::new(&theme());
                crate::theme::set_theme(draft.theme);
                self.panel.draft = Some(draft);
                self.panel.mode = Mode::Creating;
                self.panel.problem = None;
                self.panel.forget_hover_state();
                self.sync_palette(ctx);
                ctx.notify();
            }
            ThemeAction::CancelCreating => {
                self.panel.problem = None;
                self.cancel_draft();
                self.sync_palette(ctx);
                ctx.notify();
            }
            ThemeAction::PickBackground(index) => {
                let Some(draft) = self.panel.draft.as_mut() else {
                    return;
                };
                draft.choose(index);
                // Applied to the window rather than to a preview card: a
                // palette is judged against real output, which is the whole
                // reason the creator is in a panel beside a shell.
                crate::theme::set_theme(draft.theme);
                self.sync_palette(ctx);
                ctx.notify();
            }
            ThemeAction::Create => self.save_draft(ctx),
        }
    }

    /// Writes the draft into the themes folder and chooses it.
    fn save_draft(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(draft) = self.panel.draft.clone() else {
            return;
        };
        // Said on the creator, beside the button that was pressed, and not
        // only in the log: the draft stays on screen, so the person can put
        // the folder right and press again, or cancel knowing why.
        let Some(directory) = self.themes_directory.clone() else {
            log::warn!("no configuration directory, so a theme cannot be written anywhere");
            self.panel.problem =
                Some("this machine has no configuration directory to keep it in".to_owned());
            ctx.notify();
            return;
        };

        // Named after the theme it was built from, because that is the only
        // thing about it a person did not choose by clicking: Warp fills its
        // name field from the image's file name for the same reason.
        let name = self.unused_theme_name();
        match crate::theme::write_theme(&directory, &name, &draft.theme) {
            Ok(path) => log::info!("wrote {name:?} to {}", path.display()),
            Err(error) => {
                log::warn!("could not write the theme: {error:#}");
                self.panel.problem = Some(format!("{error:#}"));
                ctx.notify();
                return;
            }
        }
        self.panel.problem = None;

        self.theme_before_draft = None;
        self.panel.draft = None;
        self.panel.mode = Mode::Choosing;
        self.panel.forget_hover_state();
        self.refresh_themes();
        self.set_theme(&name, ctx);
        // After `set_theme`, because `refresh_themes` points the selection at
        // whatever was in force *before* the new theme existed.
        self.select_theme_in_force();
        self.scroll_selection_into_view();
        ctx.notify();
    }

    /// A name for a new theme that nothing on this machine is using.
    fn unused_theme_name(&self) -> String {
        let base = format!("{} variant", self.settings.theme());
        let taken = |candidate: &str| self.themes.iter().any(|theme| theme.name == candidate);

        if !taken(&base) {
            return base;
        }
        for serial in 2.. {
            let candidate = format!("{base} {serial}");
            if !taken(&candidate) {
                return candidate;
            }
        }
        base
    }

    /// Puts back the theme the creator was opened over, if it is open.
    fn cancel_draft(&mut self) {
        if self.panel.draft.take().is_none() {
            return;
        }
        self.panel.mode = Mode::Choosing;
        self.panel.forget_hover_state();

        // Back to the *name* that was in force, through the same lookup a
        // click uses: the draft was never saved, so nothing has to be undone
        // except what is on screen.
        // Looked up in the list this workspace is showing rather than through
        // `theme::named`, which reads the real themes folder: a test points
        // the folder somewhere else, and a cancel that fell back to the
        // machine's own themes would put back a palette from outside the test.
        if let Some(name) = self.theme_before_draft.take() {
            let palette = self
                .themes
                .iter()
                .find(|available| available.name == name)
                .map(|available| available.theme)
                .or_else(|| crate::theme::named(&name));
            if let Some(palette) = palette {
                crate::theme::set_theme(palette);
            }
        }
    }

    /// Keeps the row the keyboard is on inside the list.
    ///
    /// Rows are a fixed height, so this is arithmetic. Warp asks its scrollable
    /// to bring a saved child position into view; `Scrollable` has no such
    /// call, and at a fixed row height it does not need one — which is the
    /// same trade `tabs_panel` names for its own list.
    fn scroll_selection_into_view(&self) {
        let row = super::theme_panel::ROW_HEIGHT;
        let top = self.panel.selected as f32 * row;
        let mut scroll = self.panel.scroll.lock();

        let offset = scroll.offset();
        let viewport = scroll.viewport();
        if top < offset {
            scroll.scroll_to(top);
        } else if top + row > offset + viewport {
            scroll.scroll_to(top + row - viewport);
        }
    }

    /// Takes the options menu down, and forgets what the mouse was doing to
    /// it.
    ///
    /// Called when something other than a press on the list's own ground closes
    /// it — today, its own "Settings…" entry, which navigates away from the
    /// list the menu is about. Every row is about to stop existing without seeing a hover-out,
    /// and the next time the menu opens the row the pointer happened to be on
    /// would come back lit.
    fn close_menu(&mut self) {
        if !self.menu.open {
            return;
        }
        self.menu.open = false;
        self.menu.forget_hover_state();
    }

    /// Arms or disarms the detail card.
    fn hover_row(&mut self, pane: PaneId, entered: bool, ctx: &mut ViewContext<Self>) {
        // Before the card's option is asked, since this is not the card's:
        // the list holds still under the pointer whether or not a card
        // opens there.
        if entered {
            self.pointer_row = Some(pane);
        } else if self.pointer_row == Some(pane) {
            self.pointer_row = None;
            // Not at once. A leave is also what a pointer on its way from
            // one row to the next reports, across the gap between them, and
            // a list that sorted itself in that gap would move the row the
            // hand was going to.
            if self.sort_waits {
                Self::wake_at(Instant::now() + SORT_SETTLE, ctx, |workspace, ctx| {
                    workspace.keep_sorted(ctx);
                });
            }
        }

        // Read live at hover time rather than at render time, which is where
        // Warp reads it: switching the option on puts a card under the pointer
        // on the next movement rather than needing a fresh entry.
        if !self.options.show_details_on_hover {
            return;
        }

        let next = if entered {
            Some(pane)
        } else if self.hovered_row == Some(pane) {
            None
        } else {
            // A leave for a row that is not the one being tracked. The pointer
            // has already arrived somewhere else, and honouring this would
            // take down the card that just came up.
            return;
        };

        if self.hovered_row == next {
            return;
        }
        self.hovered_row = next;
        ctx.notify();
    }

    /// Writes what this window changed in the settings, off the main thread.
    ///
    /// A click must not wait on a directory being created, a lock, a file
    /// being read and written, `fsync` returning and a rename landing — so it
    /// does not. A save that fails changes nothing about the option, which has
    /// already been applied; it says so on the settings page, through
    /// `settings_save_problem`, until one lands.
    ///
    /// **What is written is what changed here, laid over the file as it is
    /// when the save lands** — never this window's whole copy. Each window is
    /// a process of its own, and a save of the whole copy took back whatever
    /// another window had written since this one read the file: a plugin
    /// revoked there was granted again by a theme chosen here. See
    /// [`Settings::write_changes`].
    ///
    /// The change is added to `settings_changes` here, on the thread it was
    /// made on, before the save is spawned. The save that writes takes all of
    /// it, so a save [`SaveOrder`] lets a later one overtake loses nothing.
    fn save_settings(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(path) = self.settings.path().map(Path::to_owned) else {
            // An ephemeral run, or a machine with no configuration directory.
            // Both were reported when the settings were loaded.
            return;
        };

        let changes = self.settings.take_changes();
        {
            let mut pending = self
                .settings_changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pending.then(changes);
            // Nothing changed, and nothing an earlier save failed to write is
            // waiting: there is nothing to say to the file.
            if pending.is_empty() {
                return;
            }
        }

        // **Only the last one asked for lands.** Browsing themes with the
        // arrow keys asks for one save per keystroke, each on its own
        // background task, racing the others to the same file — and a click on
        // one option followed by a click on another is the same race with two
        // runners. [`SaveOrder`] is the whole of the answer inside a window;
        // the lock `write_changes` takes is the answer between windows.
        let asked_at = self.saves.ask();
        let saves = self.saves.clone();
        let pending = self.settings_changes.clone();

        // On a thread of its own rather than the pool: the write may wait up
        // to `LOCK_PATIENCE` for another Crook's lock, and a wait on the pool
        // holds a worker for all of it. See `crate::PARKED_WORKERS`.
        let written = on_a_thread("crook-settings-save", move || {
            saves.write_if_last(asked_at, || write_settings(&path, &pending))
        });
        ctx.spawn(written, Self::note_settings_written).detach();
    }

    /// Writes whatever the window still has to write, here and now, as it
    /// closes — and parks the revokes among it beside the file if that
    /// cannot be done. See [`crate::settings::Parked`].
    ///
    /// A save still on its way as the window closes ends with the process,
    /// and one waiting to be tried again — the lock held, the file not
    /// reading — is never tried again at all. That is a theme lost, which is
    /// a nuisance, or a revoke lost, which is not: the next launch would run
    /// the plugin under the grant. So the pending changes are written once
    /// more, on this thread, waiting for the lock as long as a save does;
    /// and what that cannot write, it parks.
    pub fn finish_saving_the_settings(&self) {
        let Some(path) = self.settings.path().map(Path::to_owned) else {
            return;
        };
        let asked_at = self.saves.ask();
        let written = self
            .saves
            .write_if_last(asked_at, || write_settings(&path, &self.settings_changes));
        if let Some(Err((why, _))) = written {
            let pending = self
                .settings_changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            match Settings::park(&path, &pending) {
                Ok(()) => log::warn!(
                    "the settings could not be saved as the window closed ({why}); the revokes \
                     among them are kept beside the file"
                ),
                Err(error) => {
                    log::warn!("could not keep the revokes beside the settings: {error:#}")
                }
            }
        }
    }

    /// Takes home what a settings save did.
    ///
    /// A grant it set aside — the plugin was answered for elsewhere since —
    /// is a file this window has to read again, whether or not the save
    /// changed it: on the watch's next look, or here and now when there is
    /// no watch, so that the plugin is not left running on the grant. A save
    /// that found another Crook holding the lock is tried again shortly, its
    /// changes still waiting.
    fn note_settings_written(
        &mut self,
        outcome: Option<Result<bool, (String, bool)>>,
        ctx: &mut ViewContext<Self>,
    ) {
        let Some(outcome) = outcome else {
            return;
        };
        let (outcome, stale, busy) = match outcome {
            Ok(stale) => (Ok(()), stale, false),
            Err((why, busy)) => (Err(why), false, busy),
        };
        if stale {
            match self.settings_watch.as_ref() {
                Some(watch) => watch.again(),
                None => self.read_the_settings_again(ctx),
            }
        }
        if busy {
            ctx.spawn(after(SETTINGS_SAVE_RETRY), |workspace, (), ctx| {
                workspace.save_settings(ctx);
            })
            .detach();
        }
        self.note_settings_save(Some(outcome), ctx);
    }

    /// Reads `settings.json` here and now and takes it, the way a look does.
    ///
    /// For a window with no watch, whose thread did not start: nothing else
    /// would ever tell it that a grant it gave was set aside.
    fn read_the_settings_again(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(path) = self.settings.path().map(Path::to_owned) else {
            return;
        };
        // The parked files first, the way a look reads them.
        let parked = crate::settings::parked_beside(&path).parked;
        let file = match std::fs::read(&path) {
            Ok(bytes) => match crate::settings::parse_document(&bytes) {
                Ok(document) => OnDisk::Document(document),
                Err(why) => OnDisk::Unreadable(why),
            },
            Err(_) => OnDisk::Missing,
        };
        let seen = Seen {
            stamp: self.saves.quiet_at(),
            file,
            parked,
        };
        self.adopt_settings_file(seen, ctx);
    }

    /// Starts looking at `settings.json` for changes made anywhere but here.
    ///
    /// Once, as the window opens, and only for settings that came from a
    /// file: an ephemeral run has nothing to look at.
    fn watch_settings(&mut self, ctx: &mut ViewContext<Self>) {
        let Some(path) = self.settings.path().map(Path::to_owned) else {
            return;
        };
        let saves = self.saves.clone();
        self.settings_watch = SettingsWatch::start(path, SETTINGS_POLL, move || saves.quiet_at());
        self.hear_settings(ctx);
    }

    /// Waits for the next look at `settings.json`, takes it, and waits again
    /// — until the window, and the look with it, has gone.
    fn hear_settings(&self, ctx: &mut ViewContext<Self>) {
        let Some(next) = self.settings_watch.as_ref().map(SettingsWatch::next) else {
            return;
        };
        ctx.spawn(next, |workspace, seen, ctx| {
            if let Some(seen) = seen {
                workspace.adopt_settings_file(seen, ctx);
                workspace.hear_settings(ctx);
            }
        })
        .detach();
    }

    /// Takes what `settings.json` says now, as the window's own, and puts in
    /// force whatever that changed.
    ///
    /// **A grant revoked anywhere is revoked here, at once.** Another window,
    /// `--uninstall-plugin`, a person deleting a line from the file: the
    /// plugin is built again under what the file allows, the way a revoke on
    /// its own card rebuilds it, so a request it makes from then on is held
    /// to the new answer and whatever it had waiting goes with the old build.
    /// A grant given elsewhere takes effect here the same way.
    ///
    /// Every other key the same: the file's value, unless this window has
    /// changed the key and the save is still to land — then this window's,
    /// which is what the file will say once it has. A look that may have
    /// been read across one of this window's own saves is set aside and the
    /// next is asked for, because a file read between a change and its write
    /// is the file from before the change, and taking it would take the
    /// change back.
    ///
    /// A file that does not read is not taken: the window keeps the last
    /// settings that did, and says why in the log. The next save writes over
    /// it with a copy kept — see [`Settings::write_changes`].
    fn adopt_settings_file(&mut self, seen: Seen, ctx: &mut ViewContext<Self>) {
        let document = match seen.file {
            OnDisk::Document(document) => Some(Some(document)),
            OnDisk::Missing => Some(None),
            OnDisk::Unreadable(why) => {
                if let Some(path) = self.settings.path() {
                    log::warn!(
                        "{} {why}; keeping the settings this window has until it reads",
                        path.display()
                    );
                }
                // Nothing to take — except a revoke another Crook parked
                // beside it, which wins whether or not the file reads.
                if seen.parked.is_empty() {
                    return;
                }
                None
            }
        };
        // Only a look stamped quiet, and quiet at the same count now: one
        // stamped while a save was on its way — `None` — may have read the
        // file from before it, and so may one stamped before a save that has
        // landed since.
        let quiet = matches!(
            (seen.stamp, self.saves.quiet_at()),
            (Some(then), Some(now)) if then == now
        );
        if !quiet {
            if let Some(watch) = self.settings_watch.as_ref() {
                watch.again();
            }
            return;
        }

        let before = self.settings.clone();
        let waiting = {
            let mut pending = self
                .settings_changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match document {
                Some(Some(mut document)) => {
                    seen.parked.lay_over(&mut document);
                    self.settings.adopt(document, &mut pending);
                }
                Some(None) => {
                    self.settings.adopt_missing(&mut pending);
                    if !seen.parked.is_empty() {
                        self.settings.adopt_parked(&seen.parked, &mut pending);
                    }
                }
                None => self.settings.adopt_parked(&seen.parked, &mut pending),
            }
            !pending.is_empty()
        };
        self.settings_changed_under(&before, ctx);
        // Changes still waiting with nothing on its way are a save that did
        // not land — the file did not read, the folder could not be written.
        // A file that changed is a reason to try again.
        if waiting {
            self.save_settings(ctx);
        }
    }

    /// Takes `document` as what `settings.json` says now, the way a look at
    /// the file that read it would — for a test that needs it taken at a
    /// moment of its own choosing rather than at the next look.
    #[cfg(test)]
    pub(crate) fn adopt_settings_document(
        &mut self,
        document: serde_json::Map<String, serde_json::Value>,
        ctx: &mut ViewContext<Self>,
    ) {
        let seen = Seen {
            stamp: self.saves.quiet_at(),
            file: OnDisk::Document(document),
            parked: Default::default(),
        };
        self.adopt_settings_file(seen, ctx);
    }

    /// Stops looking at `settings.json`, as a window whose watch never
    /// started would have — for a test about what such a window does.
    #[cfg(test)]
    pub(crate) fn stop_watching_the_settings(&mut self) {
        self.settings_watch = None;
    }

    /// Puts in force what changed between `before` and the settings now,
    /// when it was not this window that changed it. Nothing is saved: what
    /// changed is what the file already says.
    fn settings_changed_under(&mut self, before: &Settings, ctx: &mut ViewContext<Self>) {
        let after = self.settings.clone();
        let mut changed = false;

        // The grants first, so that a plugin switched on below is built with
        // the grant the file gives it now.
        let mut regranted = Vec::new();
        let plugins: std::collections::BTreeSet<&String> = before
            .plugin_grants()
            .keys()
            .chain(after.plugin_grants().keys())
            .collect();
        for plugin in plugins {
            if before.granted_to(plugin) == after.granted_to(plugin) {
                continue;
            }
            let Ok(id) = PluginId::parse(plugin) else {
                continue;
            };
            log::info!("{plugin}'s grant changed in settings.json; building it again under it");
            self.host
                .set_granted(&id, after.granted_to(plugin).to_vec());
            regranted.push(id);
            changed = true;
        }

        // Then the switches. A plugin the registry withdrew stays out
        // whatever the file says: that is the registry's answer, not a
        // person's.
        let names: std::collections::BTreeSet<&String> = before
            .disabled_plugins()
            .iter()
            .chain(after.disabled_plugins())
            .collect();
        let mut switched = Vec::new();
        for name in names {
            let off = after.disabled_plugins().contains(name);
            if before.disabled_plugins().contains(name) == off {
                continue;
            }
            let Ok(id) = PluginId::parse(name) else {
                continue;
            };
            if off {
                self.host.unload(&id);
            } else if !self.withdrawn.contains_key(name.as_str()) {
                self.host.enable(&id, ctx);
            }
            switched.push(id);
            changed = true;
        }

        // And a plugin still running whose grant changed is built again, the
        // way a press on its card does it: a plugin reads its grant once, as
        // it builds.
        for id in regranted {
            if !switched.contains(&id) && self.host.is_loaded(&id) {
                self.host.unload(&id);
                self.host.enable(&id, ctx);
            }
        }

        if before.tab_options() != after.tab_options() {
            // An option the command line set for this run stays as it said,
            // the way it does against the file this window opened with.
            let mut options = after.tab_options();
            if self.overridden.density {
                options.density = self.options.density;
            }
            if self.overridden.granularity {
                options.granularity = self.options.granularity;
            }
            let sort_changed = options.sort_by_activity != self.options.sort_by_activity;
            self.options = options;
            if sort_changed {
                self.follow_the_sort_option(ctx);
            }
            if !options.show_details_on_hover {
                self.hovered_row = None;
            }
            let wants_diff = wants_diff_stats(options);
            self.git
                .update(ctx, |model, _| model.set_diff_stats_wanted(wants_diff));
            changed = true;
        }

        // The type size, the panel's width and whether it shows are this
        // window's own and never arrive here: see `settings::WINDOW_KEYS`.
        let was = before.general();
        if was != after.general() {
            self.general_changed(was, ctx);
            changed = true;
        }

        let theme = after.theme_for(self.system_is_dark);
        if before.theme_for(self.system_is_dark) != theme {
            let theme = theme.to_owned();
            match self.theme_before_draft.as_mut() {
                // Not over a draft: the creator has painted one on the window,
                // and a person is in the middle of choosing it. What it puts
                // back when it closes is the theme in force now.
                Some(underneath) => *underneath = theme,
                None => {
                    if self.show_theme(&theme) {
                        self.sync_palette(ctx);
                    }
                }
            }
            changed = true;
        }

        if changed || before.font_family() != after.font_family() {
            self.sync_input_keys();
            ctx.notify();
        }
    }

    /// Stops this window writing the session file. A launcher's window never
    /// writes it again, for as long as it is open. A window that left the
    /// file to another one may take it back: see
    /// `keep_the_session_if_its_keeper_closed`.
    ///
    /// For a window a launcher opened — `crook -e`, `--working-directory` —
    /// which is a quick terminal beside somebody's work rather than the work,
    /// and whose closing must not replace the tabs the next ordinary launch
    /// comes back to. The file is left exactly as the last ordinary window
    /// wrote it, and the setting is left alone too: it is a person's answer
    /// about their own windows, and flipping it here would write `false` into
    /// `settings.json` the next time anything saved the settings.
    pub fn stop_saving_the_session(&mut self) {
        self.saves_session = false;
    }

    /// Leaves the session file to the window that keeps it: this one does
    /// not write it, and says so under the header.
    ///
    /// For an ordinary window opened while another one keeps the file. Its
    /// tabs are the ones that will not come back, and a person who opened
    /// Crook expecting their tabs is owed the reason they are not here. Said
    /// once, and only while restoring tabs is on: with it off no window
    /// comes back with tabs, and there is nothing to explain — until it is
    /// turned on in this window. See `say_who_keeps_the_session`.
    pub fn leave_the_session(&mut self, ctx: &mut ViewContext<Self>) {
        self.stop_saving_the_session();
        self.left_the_session = true;
        self.say_who_keeps_the_session(session_note::SAID, ctx);
    }

    /// Makes a window that left the session the one that keeps it, if the
    /// window it left it to has closed since.
    ///
    /// When restoring is turned on here, which asks for this window's tabs to
    /// come back. Once the keeper has gone no window is left that would write
    /// any, and the file still holds what was written the last time restoring
    /// was on: the next launch would bring those tabs back instead, resume
    /// lines and all, so this window takes the file and the save after the
    /// switch writes its own over them. This is the one time a second window
    /// takes over. It does not when the keeper merely closes, because which
    /// window's tabs win is not this window's to decide until a person asks
    /// it for its own.
    fn keep_the_session_if_its_keeper_closed(&mut self) {
        if !self.left_the_session {
            return;
        }
        let Some(path) = self
            .settings
            .path()
            .map(crate::session::session_path_beside)
        else {
            return;
        };
        match crate::session::claim(&path) {
            Ok(Some(lock)) => {
                log::info!(
                    "the window that kept {} has closed; this one keeps it now",
                    path.display()
                );
                self.session_lock = Some(lock);
                self.left_the_session = false;
                self.saves_session = true;
                self.session_note = None;
            }
            Ok(None) => {}
            // This window was able to ask when it opened, so the keeper is
            // most likely still there. Leaving the file to it is what this
            // window has done all along.
            Err(error) => log::warn!("{error:#}; leaving the session to the window that keeps it"),
        }
    }

    /// Puts the line that says another window keeps the session up in a
    /// window that left it, saying `said`, while restoring tabs is on, and
    /// takes it down while it is off.
    ///
    /// When the window opens, and again when the setting is switched here.
    /// Switched on, it asks this window for what it cannot do — its tabs
    /// still go unwritten, the other window keeps the file — so the line
    /// comes back even if it was dismissed: before, the switch wrote these
    /// tabs at once, and a person who switches it and closes the window
    /// expects them back. Nothing in a window that keeps the file or that a
    /// launcher opened.
    fn say_who_keeps_the_session(&mut self, said: &'static str, ctx: &mut ViewContext<Self>) {
        if !self.left_the_session {
            return;
        }
        self.session_note = self
            .general()
            .restore_session
            .then(|| SessionNote::saying(said));
        ctx.notify();
    }

    /// The line that says another window keeps the session, while it is up.
    pub(crate) fn session_note(&self) -> Option<&SessionNote> {
        self.session_note.as_ref()
    }

    /// Writes what the window is showing, so the next one can come back to it.
    ///
    /// **On a change rather than on the way out**, because there is no reliable
    /// way out: a window closed by the window manager, a process killed, a
    /// machine that lost power — none of them runs a shutdown path, and a
    /// session file written only at exit is one that is missing exactly when
    /// somebody wanted it. Every mutation of the strip goes through
    /// [`Self::apply`], which is where this is called from, and those are rare
    /// enough — a tab opened, a pane closed, a split — that a small file per
    /// gesture is not worth debouncing.
    ///
    /// Ordered by the same [`SaveOrder`] the settings save uses, for the same
    /// reason: two gestures a millisecond apart must not race each other to the
    /// file with the earlier one winning.
    fn save_session(&self, ctx: &mut ViewContext<Self>) {
        let Some((path, session)) = self.session_to_save() else {
            return;
        };
        let asked_at = self.session_saves.ask();
        let saves = self.session_saves.clone();

        let written = ctx.background().spawn(async move {
            saves.write_if_last(asked_at, || {
                session.save_blocking(&path).map_err(|error| {
                    log::warn!("could not save the session: {error:#}");
                    format!("{error:#}")
                })
            })
        });
        ctx.spawn(written, Self::note_session_save).detach();
    }

    /// Writes the session here and now if a save asked for has not reached
    /// the file yet.
    ///
    /// For the window's last moment. A save runs on the background pool, and
    /// the pool goes with the process: a save asked for as the window closed
    /// — the place it was closed in, a tab closed on the way out — could go
    /// with it, and the next window would open on the file from before. This
    /// one overtakes those still on their way, which then find a later save
    /// asked for and write nothing. Nothing at all when every save has
    /// landed, which is almost always, and nothing in a window that does not
    /// keep the file.
    pub fn finish_saving_the_session(&self) {
        if self.session_saves.is_settled() {
            return;
        }
        let Some((path, session)) = self.session_to_save() else {
            return;
        };
        let asked_at = self.session_saves.ask();
        let written = self
            .session_saves
            .write_if_last(asked_at, || session.save_blocking(&path));
        if let Some(Err(error)) = written {
            log::warn!("could not save the session: {error:#}");
        }
    }

    /// Where the session file is and what to write in it, for a window that
    /// keeps the file; `None` for one that does not.
    fn session_to_save(&self) -> Option<(PathBuf, crate::session::Session)> {
        if !self.saves_session || !self.general().restore_session {
            return None;
        }
        // Beside the settings file, wherever that is. An ephemeral run — a
        // test, the headless snapshot — has nowhere to write its settings and
        // writes no session either; a run with its settings in a scratch
        // directory writes its session there, and never into the real one's
        // place.
        let path = self
            .settings
            .path()
            .map(crate::session::session_path_beside)?;
        let window = self
            .window_placement
            .or_else(|| self.window_size().map(crate::session::Placement::sized));
        Some((path, crate::session::Session::of(&self.tabs, window)))
    }

    /// How tall the window was when it was last laid out, or zero where it
    /// has not been — a test, a headless picture.
    pub(super) fn window_height(&self) -> f32 {
        self.window_size.get().y()
    }

    /// How big the window was when it was last laid out, if it has been.
    fn window_size(&self) -> Option<[f32; 2]> {
        let size = self.window_size.get();
        (size.x() >= 1. && size.y() >= 1.).then(|| [size.x(), size.y()])
    }

    /// Records the window's size, from the frame that is being built.
    ///
    /// Set by the delegate rather than reached for, because the size is an
    /// argument to `build_scene` and nothing in the view tree is told it.
    pub fn window_size_cell(&self) -> Rc<std::cell::Cell<Vector2F>> {
        self.window_size.clone()
    }

    /// Replaces the strip with the one a previous session described.
    ///
    /// Everything the workspace keeps *beside* the strip — mouse states, drag
    /// gestures, scroll offsets, input fields — is keyed by pane id and is
    /// brought back into step by `sync_interactions`, exactly as it is after
    /// any other mutation. Nothing here has to know what that state is.
    pub fn restore(&mut self, strip: TabStrip, ctx: &mut ViewContext<Self>) {
        self.tabs = strip;
        // The file's order is the order of whichever way the list was kept
        // when it was written, and the option may have changed since, in
        // another window or by hand.
        if self.options.sort_by_activity {
            self.tabs.sort_by_activity();
        } else {
            self.tabs.restore_arrangement();
        }
        self.sync_interactions();
        self.offer_resumes(ctx);
        self.sync_git(ctx);
        self.follow_changes(ctx);
        self.sync_input_keys();
        ctx.notify();
    }

    /// Types each restored agent's resume line into its pane's field, unsent.
    ///
    /// Unsent because the process is gone and a new one is a thing a person
    /// starts: a restore that ran `claude --continue` in every pane by itself
    /// would be a window that spends somebody's budget on the way up, in
    /// panes they have not looked at yet. What a restore can do is have the
    /// line ready, the way "Run again" does for a block — Enter in one pane,
    /// or "Resume every agent" for all of them. See
    /// [`crate::session::resume_offers`] for which line each pane gets.
    fn offer_resumes(&mut self, ctx: &mut ViewContext<Self>) {
        let offers = crate::session::resume_offers(&self.tabs, |program, resume| {
            self.settings.resume_line(program, resume)
        });
        for (pane, line) in offers {
            self.type_into_input(pane, &line, ctx);
            self.resume_offers.insert(pane, line);
        }
    }

    /// Takes a restore's resume line back out of a pane's field, if the field
    /// still holds it exactly as the restore typed it.
    ///
    /// For a launch that types into the pane itself — `--run`, `--type` —
    /// and so needs the field empty: the line would otherwise be the front
    /// half of whatever it typed. The agent stays named. A command the launch
    /// runs spends it the way any command does, and a line it only types
    /// leaves the pane what it was.
    pub fn withdraw_resume_offer(&mut self, pane: PaneId, ctx: &mut ViewContext<Self>) {
        let Some(line) = self.resume_offers.remove(&pane) else {
            return;
        };
        if let Some(input) = self.inputs.get(&pane)
            && input.editor().text() == line
        {
            input.abandon();
            ctx.notify();
        }
    }
}

/// Whether anything on screen would print a diff stat.
///
/// Warp's `needs_git_status_for_chip_ui` rule: do not pay for a subprocess when
/// nothing displays its answer. The hover card counts, because it draws the
/// chips whether or not the row's toggle is on.
fn wants_diff_stats(options: TabOptions) -> bool {
    (options.show_diff_stats && matches!(options.density, Density::Expanded))
        || options.show_details_on_hover
}

impl Entity for Workspace {
    type Event = ();
}

impl View for Workspace {
    fn ui_name() -> &'static str {
        "Workspace"
    }

    fn render(&self, app: &AppContext) -> Box<dyn Element> {
        // A new frame, for what a plugin may do once per frame rather than
        // once per call. See [`Frames`](crate::plugin::Frames).
        self.host.frames().advance();
        let frame = self.render_frame(app);
        // Every contribution is built by now — nothing in the tree is built
        // lazily — so what a plugin drew this frame, and what it did not, is
        // known. See [`Host::at_frame_end`](crate::plugin::Host::at_frame_end).
        self.host.frame_ended(self);
        frame
    }
}

impl Workspace {
    /// The frame [`View::render`] draws, between the moments it counts.
    fn render_frame(&self, app: &AppContext) -> Box<dyn Element> {
        // Which panes this frame draws, said to the shells behind them before
        // anything below asks one for its grid: a pane off screen stops
        // building snapshots nothing draws, and one coming back has its
        // snapshot built by this frame, from what it printed while it was
        // away. Said here because the render is where the answer is — see
        // `pane_is_on_screen` — so no tab switch, split, zoom or section can
        // move a pane without the frame that shows the move saying so. None,
        // in a window out of sight: a frame drawn there anyway — X11 and
        // Windows draw one for a row that changed — builds what it draws on
        // the way, once, and leaves the shells building nothing for it.
        self.terminals
            .as_ref(app)
            .draw_only(|pane| self.pane_can_be_seen(pane));

        // The panel is the full height of the window and the header starts
        // beside it, not above it. That is what puts the panel's first row in
        // the window's top-left corner — where a client-decorated macOS window
        // draws its traffic lights — and it is why `window_insets` has a
        // `panel_left` at all.
        //
        // What the sidebar holds and what the window holds are one answer,
        // asked once: a section builds both halves together, because its list
        // and its detail are two views of the same state. The tabs are the
        // window's own section and the only one no plugin contributes.
        //
        // A hidden panel is no sidebar at all rather than an empty one: the
        // body takes the column's width, and the list is not built for a
        // frame that will not draw it. Only the tabs can be hidden — see
        // [`Self::tabs_panel_is_showing`] — so a section always has its
        // column.
        // Whether the ring is drawn on the section, for the frame about to be
        // built: not while anything else has the keyboard.
        if let Some(focus) = self.section_focus() {
            focus.begin_frame(self.section_holds_keys());
        }
        let (sidebar, body) = match self.showing_section() {
            Some(id) => self
                .host
                .build_sidebar_section(id, self, app)
                .map(|(sidebar, body)| (Some(sidebar), body))
                .unwrap_or_else(|| (Some(Empty::new().finish()), Empty::new().finish())),
            None if self.tabs_panel_is_showing() => (
                Some(tabs_panel::tab_list(self, app)),
                body::render(self, app),
            ),
            None => (None, body::render(self, app)),
        };

        let mut main = Flex::column()
            .with_main_axis_size(MainAxisSize::Max)
            .with_child(header_toolbar::render(self, app));
        if let Some(note) = crash_note::render(self) {
            main.add_child(note);
        }
        if let Some(note) = session_note::render(self) {
            main.add_child(note);
        }
        if let Some(note) = connecting::render(self) {
            main.add_child(note);
        }
        let main = main.with_child(Expanded::new(1., body).finish()).finish();

        // The Themes panel is a *second* sidebar, docked between the first
        // and the work — Warp's arrangement, and the only one in which the
        // sidebar keeps whatever it was showing while a theme is chosen.
        // Composed here rather than inside a section's branch of the render:
        // that is what makes it the same panel from the tabs, the settings and
        // the plugins, instead of one section's panel and nothing anywhere
        // else.
        let mut content = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch);
        // In a window too narrow to dock them the columns float over the
        // work instead, at the same edge and in the same order, and the work
        // keeps the whole width under them. See `Self::window_is_narrow`.
        let narrow = self.window_is_narrow();
        let mut floating = Flex::row()
            .with_main_axis_size(MainAxisSize::Min)
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch);
        let mut floats = false;
        // The tabs are the one column that comes up over the work only when
        // asked, and goes again on a press beside it: they were folded away
        // to give the work the room, and a list a person has to close by hand
        // every time they pick from it would be the column back with extra
        // steps.
        let mut drawer = None;
        if let Some(sidebar) = sidebar {
            let panel = tabs_panel::render(self, sidebar);
            if self.tabs_panel_floats() {
                drawer = Some(
                    Dismiss::new(panel)
                        .modal()
                        .on_dismiss(|ctx, _| {
                            ctx.dispatch_typed_action(WorkspaceAction::from(
                                SettingsAction::CloseTabsDrawer,
                            ))
                        })
                        .finish(),
                );
            } else {
                content.add_child(panel);
            }
        }
        if self.panel.open {
            let themes = super::theme_panel::render(self, app);
            if narrow {
                floating.add_child(themes);
                floats = true;
            } else {
                content.add_child(themes);
            }
        }
        // The Changes column is docked the same way and for the same reason:
        // beside the work rather than over it, whichever section is showing.
        // Right of the Themes panel, so the two sidebars stay together at the
        // edge and the column is the one next to the pane it is about.
        if self.changes.open {
            let changes = super::changes_panel::render(self, app);
            if narrow {
                floating.add_child(changes);
                floats = true;
            } else {
                content.add_child(changes);
            }
        }
        content.add_child(Expanded::new(1., main).finish());
        let content = content.finish();

        let window = Container::new(content)
            .with_background_color(theme().ground)
            .finish();

        // Anything a plugin floats over the whole window. Anchored children of
        // a stack whose box *is* the window, so a palette is laid out against
        // the window rather than against whatever it happens to hang off, and
        // painted into an overlay layer above every menu the chrome opened.
        //
        // Asked even when there is nothing showing: a contribution that has
        // nothing to say answers `None`, which is no overlay at all, and the
        // alternative is the workspace knowing which plugin's surface is up.
        //
        // Under all of it, the columns a narrow window floats rather than
        // docks: they are the window's own chrome, and anything a plugin
        // or a question floats is over the chrome as much as over the work.
        // The Themes panel and the Changes column first, as they were
        // opened from the panel and stay up while it is put away; the
        // folded tabs over them, as a press that brought the tabs up is the
        // most recent thing asked for.
        let mut overlays: Vec<Box<dyn Element>> = Vec::new();
        if floats {
            overlays.push(floating.finish());
        }
        if let Some(drawer) = drawer {
            overlays.push(drawer);
        }
        overlays.extend(
            self.host
                .slots()
                .map(crate::plugins::window::WINDOW_OVERLAY, |build| {
                    build(self, app)
                })
                .into_iter()
                .flatten(),
        );
        // Last, so that it is painted over whatever a plugin floats: a
        // palette that was open when the desktop asked the window to close
        // is under the question, and under its modal underlay, rather than
        // over them.
        // After what a plugin floats and before the close question, which
        // beats it.
        // One face at a time: the card over the list it was opened from is
        // drawn alone.
        if let Some(card) = self.ask_card() {
            overlays.push(answering::render(self, card));
        } else if let Some(list) = self.ask_list() {
            overlays.push(answer_list::render(self, list));
        }
        if let Some(question) = self.closing_question() {
            overlays.push(closing::render(self, question));
        }
        if overlays.is_empty() {
            return window;
        }

        let mut stack = Stack::new().with_child(window);
        for overlay in overlays {
            stack.add_anchored_overlay_child(overlay, OVERLAY_ANCHOR);
        }
        stack.finish()
    }
}

/// Where a plugin's floating surface lands: the window's own top-left corner,
/// with the surface's top-left on it.
///
/// The offset is nothing, so a contribution is placed against the window and
/// puts itself where it wants inside that — which is the only way a surface
/// can be centred, since an anchor's offset is a constant and the window's
/// width is not.
const OVERLAY_ANCHOR: AnchorTo = AnchorTo {
    parent: Corner::TopLeft,
    child: Corner::TopLeft,
    offset: Vector2F::zero(),
    keep_on_screen: false,
    keep_clear_of_parent: false,
    flip_to_fit: false,
};

/// Where Crook keeps the checkouts it makes.
///
/// Its own store, under the user's data directory, and neither of the two
/// places a person would put one by hand. *Inside* the repository is a trap
/// git will not stop you falling into: a checkout under the working tree shows
/// up in `status`, in every build, and in every recursive search of the
/// project. *Beside* it means writing into a directory that belongs to whoever
/// laid the project out, and a tool that scatters siblings around somebody
/// else's `~/Work` is a tool they stop trusting.
///
/// Grouped by repository, so one store serves however many of them a person
/// works on. herdr's `~/.herdr/worktrees/<repo>/<branch>`, in the place this
/// platform keeps data rather than in a dotfile of our own.
fn worktree_store() -> Option<PathBuf> {
    dirs::data_dir().map(|directory| directory.join("crook").join("worktrees"))
}

/// Whether what a paste into this pane would reach is its shell's line
/// editor rather than a program the shell is running, as of `now`.
///
/// What the Changes column asks before it pastes a review: the lines of one
/// are commands to a shell, and a shell that turns bracketed paste on at its
/// prompt — bash 5.3 does — would take the whole of it into its line editor,
/// one Enter away from running it.
///
/// `reported` is when an agent in the pane last reported, if the pane's
/// status came from one. A full-screen program is never a shell, whatever
/// the marks under it last said. Otherwise the shell's own marks answer
/// where they can: at its prompt, or between a command ending and the next
/// prompt, it is listening, whatever an agent there last said; with a
/// command running (`C`), it is not. What they leave open is a line handed
/// to the shell that it has not answered (`Submitted`), and a shell that has
/// said nothing at all (`Unknown`):
///
/// - An agent that has reported since the line was handed over is running
///   under it: the report came from something the line started, and the
///   shell has not said that ended. That is how an agent looks when it was
///   started in a line the shell's hook never sees — bash runs no DEBUG trap
///   for a top-level `( … )`, so no `C` comes, and `D` and `A` come only
///   once it exits. Any report counts, `idle` included, since that is what an
///   agent waiting for its next instruction says; one from before the line
///   is from a command the marks have since closed.
/// - Short of that, a shell that reports marks and has not answered the line
///   is taken to be listening. It answers a command with `C` within
///   milliseconds, and until it does it may be reading the rest of the
///   line — an open quote, a here-document — in its line editor. Such a
///   shell is known by its open block not being the session's first, which
///   only a mark closes, and not by where its prompt ended: a reflow forgets
///   that, and the Changes column opening beside the pane is one.
/// - A shell that reports no marks is known only by the composer, which is
///   where its commands are typed: `Submitted` says nothing about it, since
///   Crook's own submit puts it there for the rest of the session. With no
///   composer — the one block it keeps has outgrown the viewport — the paste
///   goes to whatever is running there, asked only whether it wants
///   bracketed paste. An agent that has exited in such a pane leaves a report
///   that cannot be told from a live one's, which is what the marks are for.
pub(super) fn a_shell_is_listening(
    snapshot: &Snapshot,
    reported: Option<Instant>,
    now: Instant,
) -> bool {
    use crook_terminal::BlockState;
    if snapshot.alt_screen {
        return false;
    }
    let live = &snapshot.live_block;
    match live.state {
        BlockState::AtPrompt | BlockState::Done => true,
        // Nobody is listening in a shell that has exited, but a paste
        // written there reaches nobody either and would clear the comments
        // as sent: refused like the prompt it was at.
        BlockState::Terminated => true,
        BlockState::Executing => false,
        BlockState::Submitted | BlockState::Unknown => {
            let since_the_line = reported
                .is_some_and(|at| live.started_at.is_none_or(|handed_over| at >= handed_over));
            if since_the_line {
                false
            } else if live.id.get() > 0 {
                true
            } else {
                pane_surface::of(snapshot, now).composer
            }
        }
    }
}

/// When the agent in `pane` last reported, if the pane's status came from
/// one — rather than from nothing, or from the shell ending the command a
/// report came from. The title an agent starts with counts: it says no
/// status, but it is the agent saying it is there.
fn agent_report(pane: &Pane) -> Option<Instant> {
    match pane.session().source {
        StatusSource::Agent(at)
        | StatusSource::Title(at)
        | StatusSource::TitleAtStart(at)
        | StatusSource::TitleStoppedAsking(at)
        | StatusSource::TitleBetweenHooks(at) => Some(at),
        StatusSource::NoReport | StatusSource::CommandEnded(_) => None,
    }
}

/// The top of the working tree `directory` is in, or `directory` itself when
/// it is in none: what the Changes column looks at for a pane there.
///
/// Reads the disk, so following the focused pane runs it on the background
/// pool: see [`Workspace::look_for_checkout`]. Two callers still run it on
/// the thread that draws. The snapshot does on purpose, since it draws one
/// frame and has to have the answer first. [`Workspace::review_pane`] does
/// it for every agent pane of the tab on a press of Send, which stops the
/// window for as long as a pane's mount does when its server has gone.
fn checkout_of(directory: PathBuf) -> PathBuf {
    crate::git::discover(&directory)
        .and_then(|layout| layout.work_tree)
        .unwrap_or(directory)
}

/// What became of a checkout the × or a sweep asked to remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    /// git removed it.
    Gone,
    /// A pane of the window is working in it, so git was not asked.
    InUse,
}

/// What a sweep has to say once it ends, counted as it goes: see
/// [`Workspace::remove_next`].
#[derive(Debug, Default)]
struct Tally {
    /// The checkouts git would not let go.
    refused: usize,
    /// The ones a pane of this window had entered by their turn, which are
    /// left standing without asking git: a checkout is on the list for having
    /// no pane in it, and nothing locks it again when one comes back — a
    /// reopened tab, a restored session, a shell's `cd` — so git would have
    /// nothing to refuse over. See [`remove_unless_in_use`].
    in_use: usize,
    /// The ones git took out of the repository without deleting every file
    /// in them, each by its name in the list and the directory the files are
    /// in. Gone, as far as the list is concerned, and said apart from the
    /// ones that would not go.
    left_behind: Vec<(String, PathBuf)>,
}

/// Removes the checkout at `path` unless one of `panes` — where the window's
/// panes were as the removal started — is in it, taking Crook's lock off it
/// first when `release` says to.
///
/// **Blocking**: resolving where the panes are, and then git. The panes are
/// asked about here, off the frame, because a shell reports the directory it
/// `cd`ed into spelled the way it got there — through `~/code`, linked to
/// another disk — while git lists a checkout by its real path, and only
/// resolving both finds that shell. Nothing else would stop git over it:
/// a checkout is offered for having no pane in it, Crook's lock comes off as
/// the last pane leaves, and a pane that comes back — a reopened tab, a
/// restored session, a `cd` — brings no lock with it.
fn remove_unless_in_use(
    repository: &Path,
    path: &Path,
    panes: &[PathBuf],
    release: bool,
    force: bool,
    store: Option<&Path>,
) -> Result<Removal, crate::git::worktree::Error> {
    if a_directory_is_in(panes, path) {
        return Ok(Removal::InUse);
    }
    if release {
        crate::git::worktree::release(repository, path)?;
    }
    remove_checkout(repository, path, force, store)?;
    Ok(Removal::Gone)
}

/// Whether any of `directories` is `checkout` or under it, spelled the way
/// git spells the checkout or reached through a link.
///
/// **Blocking**, when none is under it as spelled: a `realpath` for the
/// checkout and for each directory. A directory that no longer resolves is
/// counted by its spelling alone. Resolving also matches a Windows short name
/// (`RUNNER~1`) against git's long one.
fn a_directory_is_in(directories: &[PathBuf], checkout: &Path) -> bool {
    if directories
        .iter()
        .any(|directory| directory.starts_with(checkout))
    {
        return true;
    }
    let Ok(checkout) = std::fs::canonicalize(checkout) else {
        return false;
    };
    directories.iter().any(|directory| {
        std::fs::canonicalize(directory).is_ok_and(|directory| directory.starts_with(&checkout))
    })
}

/// Removes the checkout at `path`, and then the directories of `store` it
/// leaves with nothing in them.
///
/// **Blocking**, both halves, and the second only after the first has
/// succeeded: a checkout git refused to remove is still in its directory, and
/// the directories above it are not empty anyway — nor are they above one git
/// could only half remove, whose directory stays with the files it could not
/// delete. The branch stays, as it always has — see
/// [`crate::git::worktree::remove`].
pub(super) fn remove_checkout(
    repository: &Path,
    path: &Path,
    force: bool,
    store: Option<&Path>,
) -> Result<(), crate::git::worktree::Error> {
    crate::git::worktree::remove(repository, path, force)?;
    if let Some(store) = store {
        crate::git::worktree::prune_empty_parents(store, path);
    }
    Ok(())
}

/// What [`Workspace::filtered_rows`] answered, as the copy of a selection is
/// handed it.
fn as_filter(filtered: Option<&(BlockId, Rc<Vec<usize>>, usize, usize)>) -> Option<Filter<'_>> {
    filtered.map(|(block, kept, ..)| Filter {
        block: *block,
        kept,
    })
}

/// The chord that flips one of the find bar's two switches while the bar has
/// the keyboard: the case switch, or — with `regex` — the pattern one.
///
/// VS Code's pair, `alt-c` and `alt-r`, and on macOS with the Command VS Code
/// puts beside the Option there: Option alone *types* on a Mac — `ç`, `®` —
/// and somebody searching for either would flip a switch instead. Off macOS
/// the field types nothing under Alt (`typed_intent` refuses it), no shipped
/// binding is on either chord on either platform, and the match is exact, so
/// the AltGr that Windows reports as Ctrl-Alt still types its character.
///
/// One spelling for the key the bar answers to and for the note its switch
/// shows under the pointer, so the two cannot come to disagree.
pub(super) fn find_switch_chord(regex: bool, platform: Platform) -> Keystroke {
    Keystroke::new(
        if regex { "r" } else { "c" },
        crookui_core::event::Modifiers {
            alt: true,
            cmd: platform == Platform::Mac,
            ..Default::default()
        },
    )
}

/// Which of the find bar's switches a keystroke flips on `platform`, if
/// either.
pub(super) fn find_switch_for(keystroke: &Keystroke, platform: Platform) -> Option<FindAction> {
    [FindAction::ToggleCase, FindAction::ToggleRegex]
        .into_iter()
        .find(|switch| {
            *keystroke == find_switch_chord(*switch == FindAction::ToggleRegex, platform)
        })
}

/// Whether a keystroke is this platform's "copy" chord: cmd-c on macOS, and
/// ctrl-shift-c off it, where bare ctrl-c is the interrupt the tty must keep.
fn is_copy_chord(keystroke: &Keystroke) -> bool {
    let modifiers = keystroke.modifiers;
    if keystroke.key != "c" {
        return false;
    }
    match Platform::current() {
        Platform::Mac => modifiers.cmd && !modifiers.ctrl && !modifiers.alt && !modifiers.shift,
        Platform::Other => modifiers.ctrl && modifiers.shift && !modifiers.cmd && !modifiers.alt,
    }
}

impl TypedActionView for Workspace {
    type Action = WorkspaceAction;

    fn handle_action(&mut self, action: &WorkspaceAction, ctx: &mut ViewContext<Self>) {
        match *action {
            WorkspaceAction::Tab(action) => {
                // Anything asked of the strip ends the search, and this is the
                // only place that can say so for *every* way of asking: a click
                // on a row, the `+`, a close button, a split, a chord. The
                // person found what they were looking for — or stopped looking
                // — and both mean the same two things. The keyboard is the
                // half that has to happen: a box that kept it after a row was
                // clicked would collect the first command typed into the tab it
                // opened, which is the trap this whole box is arranged around.
                //
                // Except while a row is being carried. A drag asks the strip
                // for something on every event it produces, and clearing the
                // query on the first of them would put every filtered-out tab
                // back into the list *under the hand* — the rows the gesture is
                // being measured against would all be different ones, halfway
                // through. The query is a thing about the list, and this
                // gesture is a thing about one row of it.
                if self.panel_drag.carrying().is_none() {
                    self.stop_searching();
                }
                // Tabs brought up over a narrow window were brought up to
                // choose one, and a choice made is the drawer's job done: the
                // tab chosen, or the one the `+` opened, is what the person
                // wants to see, and it is under the panel.
                if self.tabs_panel_floats()
                    && matches!(action, TabAction::Select(_) | TabAction::New)
                {
                    self.set_tabs_drawer_open(false, ctx);
                }
                // A comment being typed is kept, and the keyboard goes back
                // to the strip for the same reason the search box's does: a
                // click on a pane is a person who has finished typing here.
                if self.changes.focus_draft(false) {
                    self.sync_input_keys();
                }
                // And anything a plugin hung off a place in the interface. A
                // panel under a chip in a pane is drawn by that pane; asking
                // the strip for anything is the gesture that can stop it being
                // drawn, and a panel nobody can see must not still own the
                // keyboard. See `Host::claim_panel`.
                if self.host.take_panels_down() {
                    self.sync_input_keys();
                }
                // A close that would end something still working waits for
                // an answer. Here rather than in `apply`, which is how a
                // shell that has exited closes its own pane — there is
                // nothing left there to ask about.
                if let Some(close) = Close::of(action)
                    && self.ask_before(close, ctx)
                {
                    return;
                }
                if self.apply(action, ctx) == TabEffect::CloseWindow {
                    (self.quit)();
                }
            }
            WorkspaceAction::ShowSection(section) => {
                if self.host.take_panels_down() {
                    self.sync_input_keys();
                }
                if section
                    .is_some_and(|id| self.host.sidebar_section_key(id) == Some(SETTINGS_SECTION))
                {
                    // One of the two gestures that can precede choosing a
                    // theme — the other is opening the panel — and therefore
                    // one of the two moments worth walking the themes folder.
                    self.refresh_themes();
                }
                self.show_section(section, ctx);
            }
            WorkspaceAction::Options(action) => self.apply_option(action, ctx),
            WorkspaceAction::Settings(action) => self.apply_settings(action, ctx),
            WorkspaceAction::Search(action) => self.apply_search(action, ctx),
            WorkspaceAction::Find { pane, action } => self.apply_find(pane, action, ctx),
            WorkspaceAction::Theme(action) => self.apply_theme_action(action, ctx),
            WorkspaceAction::Changes(action) => self.apply_changes_action(action, ctx),
            WorkspaceAction::Window(action) => self.apply_window_action(action, ctx),
            WorkspaceAction::Ending(answer) => self.answer_closing(answer, ctx),
            WorkspaceAction::Asking(action) => self.apply_ask_action(action, ctx),
            WorkspaceAction::TabMenu(action) => self.apply_tab_menu(action, ctx),
            WorkspaceAction::Worktree(action) => self.apply_worktree(action, ctx),
            WorkspaceAction::Block(action) => self.apply_block(action, ctx),
            WorkspaceAction::HoverRow { pane, entered } => self.hover_row(pane, entered, ctx),
            WorkspaceAction::ResizeTabsPanel { width, save } => {
                self.resize_tabs_panel(width, save, ctx);
            }
            WorkspaceAction::OpenPullRequest(pane) => self.open_pull_request(pane),
            WorkspaceAction::ReleaseSelection(pane) => self.release_selection(pane, ctx),
            WorkspaceAction::PastePrimary(pane) => self.paste_primary(pane, ctx),
            WorkspaceAction::LookForPath(pane) => self.look_for_path(pane, ctx),
            WorkspaceAction::OpenPath(pane) => self.open_path(pane),
            WorkspaceAction::Complete(pane) => self.request_completions(pane, ctx),
            WorkspaceAction::CrashNote(action) => self.apply_crash_note(action, ctx),
            WorkspaceAction::DismissSessionNote => {
                self.session_note = None;
                ctx.notify();
            }
            WorkspaceAction::ResumeAgents => self.resume_every_agent(ctx),
            WorkspaceAction::Run(id) => self.run_action(id, ctx),
            WorkspaceAction::Dismiss(id) => self.run_dismissal(id, ctx),
            WorkspaceAction::RunAbout(id, subject) => {
                // Said, then run, which is the gesture a picker's row makes
                // by hand: the handler takes what was said. A subject nothing
                // was ever interned for cannot arrive — the enum is built
                // from `subject` — but a lookup that missed would run the
                // action about nothing, which is what a chord does.
                let said = self.subjects.borrow().text_of(subject);
                if let Some(said) = said {
                    self.host.say(said);
                }
                self.run_action(id, ctx);
            }
            // The keystroke has already been written down by `action_for`, and
            // there is nothing on screen that says a chord is half typed —
            // there is no status bar to say it in. What this arm does is what
            // the action exists for: swallow the key. A modifier pressed on
            // its own while a chord is being recorded arrives here for the
            // same reason and is swallowed the same way.
            WorkspaceAction::Chord => {}
            WorkspaceAction::ReopenClosedTab => self.reopen_closed_tab(ctx),
            WorkspaceAction::NewWindow => self.open_new_window(),
        }
    }
}

/// Everything an action has been run about, interned. See
/// [`Workspace::subject`].
///
/// The list is what a [`Subject`] indexes into and the map is how a text
/// finds its place in it: the Store interns one subject per row per frame,
/// and a scan of everything ever said would make a frame of a long list
/// cost the square of its length.
#[derive(Default)]
struct Subjects {
    said: Vec<String>,
    places: HashMap<String, Subject>,
}

impl Subjects {
    /// The subject for `text`, minted the first time it is asked for.
    fn intern(&mut self, text: &str) -> Subject {
        if let Some(subject) = self.places.get(text) {
            return *subject;
        }
        let subject = Subject(self.said.len());
        self.said.push(text.to_owned());
        self.places.insert(text.to_owned(), subject);
        subject
    }

    /// What `subject` stands for.
    fn text_of(&self, subject: Subject) -> Option<String> {
        self.said.get(subject.0).cloned()
    }
}
