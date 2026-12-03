//! The tab panel's rows, the two places anything may be pinned to one, and
//! the menu a secondary press opens.
//!
//! The rows themselves are still drawn by `workspace::tabs_panel::row`; what
//! this plugin owns is the pair of slots at the head of one — the 24px mark
//! that stands for the tab, and the small badge on its corner. Owning them is
//! what makes the leading edge of a row something other things can reach: it
//! used to be a status-coloured disc and nothing else, drawn by a private
//! function with no way in.
//!
//! # Why two slots and not one
//!
//! Because the two answer different questions. The mark says *what this tab
//! is* — a disc, a picture, a letter — and there is one of it, so
//! [`TAB_ROW_MARK`] is [`Cardinality::Single`] for the reason the header's
//! slot is: a row is 24 pixels wide at the front and two plugins drawing over
//! one another there is not a layout, it is a collision. The badge says *one
//! more thing about it* — that this checkout is a worktree, that this agent
//! wants an answer — and it is a second slot rather than a second contribution
//! to the first because a plugin that wanted to add a mark should not have to
//! take the tab's own away to do it.
//!
//! # Why the disc is not a contribution
//!
//! It would have been the tidier arrangement, and it is the wrong one. A
//! contribution to a row slot may **decline a row** — that is what
//! [`RowContribution`](crate::plugin::RowContribution) answering `None` means,
//! and it is the whole reason a badge on the worktrees only is expressible at
//! all. If the disc were a contribution at order 100, a plugin that won the
//! slot and then declined a row would leave that row with nothing at its
//! front, because `Slots::one` hands back the lowest order and does not go
//! looking for a second opinion. So the disc is what the *host* draws when
//! the slot has nothing to say, and "declined" means "as it was" rather than
//! "empty" — which is the only meaning a person reading the panel could
//! predict. The `Z` on the corner of a zoomed pane's row is the host's for the
//! same reason, and it yields the corner to any plugin's badge.
//!
//! The disc has one alternative, and it is the host's too: under the
//! Appearance page's "Status marks" a person can ask for a glyph per state
//! in the status colour instead of a filled dot, for the eye the colour alone
//! says nothing to. It is the same answer to the same empty slot — a plugin
//! that took the mark replaces both, and one that declined a row gets
//! whichever the setting says. A folded group's heading borrows that answer
//! for the worst of the rows it hides — see [`group_rollup`] — since it has
//! no row of its own to offer the slot for.
//!
//! This plugin owns [`TAB_MENU_ENTRIES`] — the place a tab's context menu is
//! made of — and contributes the entries that are about a tab as such: putting
//! it in a group, copying what it says, closing it. The popup those rows land
//! in is drawn by [`workspace::tab_context_menu`](crate::workspace), for the
//! reason every surface in this application is drawn by the workspace: an
//! element tree is native work. What is owned *here* is the slot, and owning
//! it is what makes a tab's menu something a stranger's plugin can put a row
//! in — the same move `crook/header` made for the header's right-hand side.
//!
//! # Why these entries are commands
//!
//! Every one of them is registered with
//! [`register_command`](crate::plugin::Host::register_command) rather than
//! wired straight to a click, so the palette lists them and a person can bind
//! a chord to one. That is not generosity; it is what an entry *is* once the
//! menu is a slot. A row that dispatched a `WorkspaceAction` of its own would
//! be reachable by exactly one gesture, and the enum would grow an arm per row
//! — which is the arrangement `WorkspaceAction::Run` was built to end.
//!
//! # Renaming, which is the whole of why the host has a field registry
//!
//! Two of these entries turn into a text field, and until this plugin was
//! written nothing outside the binary could have done that. A plugin could put
//! a popup on screen, draw a box in it and claim Escape — and still have
//! nowhere for a keystroke to land, because which field is listening is a fact
//! the element tree cannot work out and `Workspace::sync_input_keys` answered
//! by naming, in source, every field in the window. There were two, and
//! neither was a plugin's.
//!
//! [`Host::claim_field`](crate::plugin::Host::claim_field) is the other half
//! of [`claim_surface`](crate::plugin::Host::claim_surface), and the two are
//! used together here: the surface claims Enter and Escape while a rename is
//! being typed, and the field is what the letters in between land in. Nothing
//! about renaming is in the menu's shell — it draws the field, and that is the
//! whole of its involvement.
//!
//! **A rename lives exactly as long as the menu it is typed in.** The field is
//! a row of that menu and has nowhere else to be drawn, so the menu going is
//! the rename being given up, by whatever path it went. Escape and Enter end
//! it here; everything else that closes the menu — a press outside it, the
//! question a close asks, a section covering the list, its tab closing — is
//! the workspace's, and a rename that waited to be told by each of them used
//! to outlive the ones that did not tell it: the shell under the menu took no
//! letters, and the next Enter gave the half-typed name to whatever tab was
//! active. So the surface is claimed with
//! [`claim_surface_inside`](crate::plugin::Host::claim_surface_inside), which
//! asks on every `sync_input_keys` whether that menu is still up, and the
//! field's claim asks the same question; neither has a path to be forgotten
//! by.
//!
//! The state is a `Cell` on an `Rc` the contributions and the handlers share,
//! which is how a native plugin owns anything: `build` runs before the
//! workspace exists, so a plugin's state cannot live in the workspace and its
//! closures cannot borrow one.
//!
//! # What a command acts on when no menu is up
//!
//! [`Workspace::menu_target`](crate::workspace::Workspace::menu_target): the
//! tab and pane the menu was opened over, and failing that the active tab's
//! focused pane. A command reached from the palette or from a chord therefore
//! means the tab a person is looking at, which is the only thing it could
//! sensibly mean, and the same handler serves both without a branch.

use crookui_core::elements::{MouseStateHandle, Padding};
use crookui_core::fonts::{FamilyId, Properties, Weight};
use crookui_core::icons::Lucide;
use crookui_core::prelude::*;

use crook_plugin::{ActionName, Cardinality, Manifest, PluginId, SlotId, Tier};

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;

use crate::git::GitFacts;
use crate::input_keys::Platform;
use crate::plugin::{ActionId, BuildError, Host, Plugin, Showing};
use crate::plugins::header::HEADER_LEFT;
use crate::settings::{Granularity, StatusMarks};
use crate::tab::{
    AgentStatus, GroupId, PaneId, Tab, TabAction, TabColor, TabEmoji, TabId, TabStrip,
};
use crate::text_input::TextInput;
use crate::theme::theme;
use crate::workspace::tab_context_menu::{
    EMOJI_COLUMNS, emoji_grid_entry, entry, field_entry, inert_entry, submenu_entry, swatch_entry,
};
use crate::workspace::{
    AskAction, OptionsAction, TabMenuAction, Workspace, WorkspaceAction, status_color,
};

/// The mark at the head of a tab's row.
pub const TAB_ROW_MARK: SlotId = SlotId::new("tab.row.mark");

/// The small mark on the corner of that one.
pub const TAB_ROW_BADGE: SlotId = SlotId::new("tab.row.badge");

/// Warp's `VERTICAL_TABS_ICON_SIZE`: the box a mark is drawn in, reserved on
/// every row in both densities so that every row's text starts at the same x.
pub const MARK_SIZE: f32 = 24.;

/// Warp's `CIRCLE_RATIO` from `ui_components/icon_with_status.rs`: the disc
/// fills 76% of that box and the rest is breathing room.
const DISC_RATIO: f32 = 0.76;

/// How much of the box the badge on its corner takes.
///
/// Warp hangs a status ring off the bottom-right of its own 24px mark at
/// roughly this fraction, and the number is doing one job: a badge large
/// enough to read as a second thing and small enough that what it sits on is
/// still recognisable. Below about a third it is a smudge; above a half it is
/// two marks fighting.
const BADGE_RATIO: f32 = 0.46;

/// The ring drawn round the badge, in the panel's own ground.
///
/// Without it a badge overlapping a mark of a similar tone reads as one dented
/// shape rather than as a mark on a mark. The colour is
/// [`surface`](crate::theme::Theme::surface) in every state rather than
/// whatever the row is painted with: a selected row's ground is the
/// foreground at ten percent *over* that surface, and a ring that tried to
/// match it would be one more colour to keep in step with the row for a
/// difference of ten percent on eleven pixels. What this draws instead is a
/// hole in the mark, which is what a badge on an avatar has always been.
const BADGE_RING: f32 = 1.5;

/// The letter on the corner of a zoomed pane's row, in points.
///
/// What fits inside the ring with a pixel to spare: the badge is eight pixels
/// across, and a capital of this size is a shape at that width rather than a
/// smudge.
const ZOOM_LETTER_SIZE: f32 = 7.;

/// What a row is, for a plugin being asked what to draw on it.
///
/// Borrowed rather than owned: it is made once per row per frame, and a
/// contribution that wanted to keep any of it can copy what it needs. Every
/// field here is something the panel already had — nothing is gathered for
/// the sake of this struct, because a fact that costs a syscall per row per
/// frame is a fact this cannot afford to carry.
pub struct TabRow<'a> {
    /// The tab the row stands for.
    pub tab: TabId,
    /// The pane inside it the row is drawn for, which under `Panes`
    /// granularity is one of several.
    pub pane: PaneId,
    /// What the row's first line says.
    pub title: &'a str,
    /// Whether this is the tab being looked at.
    pub active: bool,
    /// What the agent in the pane is doing.
    pub status: AgentStatus,
    /// Where the pane is working, when it has answered where that is.
    pub directory: Option<&'a Path>,
    /// What git knows about that directory, when it is in a repository and the
    /// answer has come home.
    pub git: Option<&'a GitFacts>,
    /// How many rows before this one, in panel order, are working in the same
    /// [`place`].
    ///
    /// Zero for all but the second and later rows in one directory, and the
    /// only reason it is here: a row is named to a plugin as a hash of where
    /// it is working, every tab opened from the window starts in Crook's own
    /// directory, and a person with four tabs in one checkout was four rows
    /// that every plugin could only see as one. See [`place_ordinal`].
    pub nth: usize,
}

/// What a row is *called*, where a plugin's key is concerned: where it is
/// working, or what it says when nothing has answered where that is.
///
/// A borrow in both cases and on the path anything is likely to be — a
/// directory that is valid UTF-8 is a `Cow::Borrowed` — because this is asked
/// asked of every row *before* each row, once a frame, by [`place_ordinal`],
/// and a rule that allocated to compare two rows would be a panel allocating
/// with the square of its tabs.
pub fn place<'a>(directory: Option<&'a Path>, title: &'a str) -> Cow<'a, str> {
    directory.map_or(Cow::Borrowed(title), Path::to_string_lossy)
}

/// Which of the rows working in one place this one is, counted in panel order.
///
/// A row's key is a hash of [`place`] and nothing else, which is what makes it
/// the same number tomorrow — a `PaneId` is minted from a counter and means
/// nothing in a later process, so an id could not have done this job. The cost
/// of that is the collision this counts past: every session starts in the
/// directory Crook itself was started in, so a window of new tabs is a window
/// of rows that are all *the same place*, and a plugin drawing a mark per tab
/// drew one mark on all of them.
///
/// The ordinal is what a restored session brings back rather than what a
/// process mints: `session.json` remembers the panes in order, so the second
/// tab in a checkout is the second one again tomorrow and keeps its mark.
/// Closing the first of them does move the second's — it is now the first —
/// and that is the honest price of naming a row by where it works rather than
/// by an identity nothing outlives the process to carry.
pub fn place_ordinal(strip: &TabStrip, pane: PaneId) -> usize {
    let Some(mine) = strip.pane(pane) else {
        return 0;
    };
    let mine = place(
        mine.session().working_directory.as_deref(),
        mine.session().display_title(),
    );

    strip
        .panes()
        .take_while(|(_, other)| other.id() != pane)
        .filter(|(_, other)| {
            place(
                other.session().working_directory.as_deref(),
                other.session().display_title(),
            ) == mine
        })
        .count()
}

/// Every row in the menu a tab's secondary press opens.
///
/// A list rather than a single, and ordered in bands of
/// [`BAND`](crate::workspace::tab_context_menu::BAND) — see that module for
/// what a band buys and why it is a division of `order` rather than a field.
pub const TAB_MENU_ENTRIES: SlotId = SlotId::new("tab.menu.entries");

/// What a rename in progress is about.
///
/// Two entries and not one, because a tab and its pane are two names that mean
/// different things — the tab's is what the panel's heading says about a piece
/// of work, the pane's is what a row says about one agent — and a tab with one
/// pane shows only the second of them. Warp offers both for the same reason.
#[derive(Copy, Clone, PartialEq, Eq)]
enum Renaming {
    /// The tab the menu is on.
    Tab,
    /// The pane whose row it was opened over.
    Pane,
    /// The tab's emoji, which is typed into the same field as a name: one
    /// grapheme, pasted from a system picker or chosen from the grid under it.
    Emoji,
}

/// What a rename field says before anything is typed into it.
const RENAME_PLACEHOLDER: &str = "name";

/// What the emoji field says while it is empty, which is also what Enter on
/// it then does.
const EMOJI_PLACEHOLDER: &str = "search, or paste an emoji";

/// Whether a rename is being typed, and what it is about.
///
/// The flag the surface is raised by lives in here beside the answer rather
/// than next to it, because the two must never disagree: a surface left up
/// with nothing being renamed would go on eating Escape from the menu, and one
/// left down would leave Enter to be typed into a shell nobody can see.
/// Setting them apart is a bug waiting for the one path that forgets.
///
/// The menu it is typed in is kept here for the same reason. Which menu is up
/// is the workspace's to say, and a rename that did not know which one it
/// belonged to could only be told when that one closed — by every path that
/// closes it, which is the list nobody keeps.
#[derive(Default)]
struct Rename {
    /// What is being renamed, if anything.
    what: Cell<Option<Renaming>>,
    /// The menu it is being typed in: the tab and row that menu was opened on.
    menu: Cell<Option<(TabId, PaneId)>>,
    /// The name the field opened with, which an Enter that changed nothing
    /// hands back unchanged.
    opened: RefCell<String>,
    /// The host's flag for this plugin's surface, once it has been claimed.
    surface: RefCell<Option<Showing>>,
}

impl Rename {
    /// Starts one in `menu`, with the field showing `opened`.
    fn begin(&self, what: Renaming, menu: (TabId, PaneId), opened: String) {
        self.what.set(Some(what));
        self.menu.set(Some(menu));
        self.opened.replace(opened);
        self.raise();
    }

    /// Ends one, and says what it was about and what the field opened with.
    fn end(&self) -> Option<(Renaming, String)> {
        let was = self.what.take();
        self.menu.take();
        let opened = self.opened.take();
        self.raise();
        was.map(|what| (what, opened))
    }

    /// What is being renamed, if anything.
    fn what(&self) -> Option<Renaming> {
        self.what.get()
    }

    /// Whether one is being typed and the menu it is typed in is still the
    /// one that is up.
    ///
    /// The same menu rather than any menu: one put up on another row without
    /// this one closing first would otherwise draw this field, and hand what
    /// was typed for one tab to the next.
    fn is_in_its_menu(&self, workspace: &Workspace) -> bool {
        self.menu
            .get()
            .is_some_and(|menu| open_menu(workspace) == Some(menu))
    }

    /// Puts the surface's flag where the answer is.
    fn raise(&self) {
        if let Some(surface) = self.surface.borrow().as_ref() {
            surface.set(self.what.get().is_some());
        }
    }
}

/// The plugin that owns the tabs' menu.
///
/// It holds the one thing a menu of contributions cannot hold for it: which of
/// its two rename entries is being typed into. `Rc` because the contributions
/// and the action handlers are closures that outlive `build` and share it.
#[derive(Default)]
pub struct Tabs {
    rename: Rc<Rename>,
}

impl Tabs {
    /// A plugin with nothing being renamed.
    pub fn new() -> Self {
        Self::default()
    }
}

/// The tab's menu that is up, as the tab and row it was opened on.
///
/// Not [`Workspace::menu_target`] alone, which answers with the active tab
/// when no menu is up — the right thing for a command to act on, and no menu
/// at all to type a name in.
fn open_menu(workspace: &Workspace) -> Option<(TabId, PaneId)> {
    workspace
        .tab_context_menu()
        .is_open()
        .then(|| workspace.menu_target())
        .flatten()
}

/// What the thing a rename is about is called right now.
///
/// `None` where there is no tab at all, which is a window on its way out.
fn current_name(workspace: &Workspace, what: Renaming) -> Option<String> {
    let (tab, pane) = workspace.menu_target()?;
    let tab = workspace.tabs().get(tab)?;
    Some(match what {
        Renaming::Tab => tab.name().to_owned(),
        Renaming::Pane => tab.panes().get(pane)?.title().to_owned(),
        Renaming::Emoji => tab
            .emoji()
            .map(|emoji| emoji.as_str().to_owned())
            .unwrap_or_default(),
    })
}

impl Plugin for Tabs {
    fn manifest(&self) -> &'static Manifest {
        manifest()
    }

    fn mark(&self) -> Option<Lucide> {
        Some(Lucide::Rows3)
    }

    fn build(&mut self, host: &mut Host, _: &mut ViewContext<Workspace>) -> Result<(), BuildError> {
        host.declare_row_slot(TAB_ROW_MARK, Cardinality::Single);
        host.declare_row_slot(TAB_ROW_BADGE, Cardinality::Single);
        host.declare_slot(TAB_MENU_ENTRIES, Cardinality::List);

        // "Pin tab" and "Unpin tab" are one action under one name, because
        // they are one gesture: a person reaches for the row that says what
        // will happen, and a palette that offered both would offer one that
        // does nothing on whichever tab is in front of them.
        host.register_command(action("pin-tab"), "Pin tab", |workspace, ctx| {
            let Some((tab, _)) = workspace.menu_target() else {
                return;
            };
            workspace.close_tab_context_menu(ctx);
            workspace.handle_action(&WorkspaceAction::Tab(TabAction::TogglePin(tab)), ctx);
        });

        // One name for both directions, for the reason "Pin tab" has one:
        // the row says which way it will go. What it sets is the person's
        // own mark and not the agent's status — an operator who glanced at
        // ten agents and wants this one to say "still waiting on you" again
        // is not answering for the agent, and clearing it takes back only
        // what a person or a bell asked for, never what the agent said.
        host.register_command(
            action("mark-waiting"),
            "Mark tab as waiting",
            |workspace, ctx| {
                let Some((_, pane)) = workspace.menu_target() else {
                    return;
                };
                // One entry with three names — see `waiting_entry_label` —
                // and one rule: whatever the row was asking for is taken
                // back, and a row that asked for nothing is marked.
                let asked = workspace
                    .tabs()
                    .pane(pane)
                    .is_some_and(|pane| pane.session().asks_for_a_look());
                workspace.close_tab_context_menu(ctx);
                workspace.update_session(pane, ctx, |session| {
                    session.attention = None;
                    session.marked = !asked;
                });
            },
        );

        // One name for both directions, as "Pin tab" has. The row under the
        // menu is a pane where the list shows panes and a whole tab where it
        // shows tabs, and what is muted is what the row stands for: a tab
        // whose other pane still called would not be muted to the person
        // who muted it.
        host.register_command(action("mute"), "Mute tab", |workspace, ctx| {
            let Some((tab, pane)) = workspace.menu_target() else {
                return;
            };
            let Some(open) = workspace.tabs().pane(pane) else {
                return;
            };
            let muted = !open.session().muted;
            let panes: Vec<PaneId> = match workspace.options().granularity {
                Granularity::Panes => vec![pane],
                Granularity::Tabs => workspace
                    .tabs()
                    .get(tab)
                    .map(|tab| tab.panes().iter().map(|pane| pane.id()).collect())
                    .unwrap_or_default(),
            };
            workspace.close_tab_context_menu(ctx);
            workspace.mute(&panes, muted, ctx);
        });

        // The answer to "why is this row amber", which the row itself cannot
        // give: the dot is one colour and the reasons are five. A panel that
        // hangs off the menu rather than a status line on the row, because
        // it is read once, when somebody wonders, and a row that said all of
        // it all the time would be a row nobody could scan.
        let explains = host.register_command(
            action("explain-status"),
            "Why this status",
            |workspace, ctx| {
                let Some((tab, pane)) = workspace.menu_target() else {
                    return;
                };
                // From the palette or a chord there is no menu for the panel
                // to hang off, so the menu comes up first, on the row being
                // looked at — the way "Tab menu" brings the tabs up first.
                if !workspace.tab_context_menu().is_open() {
                    workspace.handle_action(&WorkspaceAction::ShowSection(None), ctx);
                    workspace.handle_action(&TabMenuAction::Open { tab, pane }.into(), ctx);
                }
                workspace.handle_action(&TabMenuAction::ToggleExplanation.into(), ctx);
            },
        );

        // The way to the card an agent's question is answered on, and to the
        // list of every one the window holds: a gesture, and the only kind of
        // thing that opens either. A question arriving puts nothing up and
        // takes no focus. The card's answers are not commands at all — see
        // `workspace::answering` — and the list's rows only open a card.
        let answers = host.register_command(
            action("answer-waiting"),
            "Answer waiting agent",
            |workspace, ctx| workspace.answer_waiting_agent(ctx),
        );
        // A suggestion, as `next-waiting`'s is, and safe to press by habit
        // for the reason a row is: it opens the list, or a card that waits
        // a second before anything on it answers. `cmd-i` is nobody's on
        // macOS — the field's own cmd chords are five letters, and I is not
        // one — and off it, the field takes no Shifted ctrl letter but copy
        // and undo's, and bare ctrl-i is Tab to the tty.
        host.suggest_binding(
            match Platform::current() {
                Platform::Mac => "cmd+i",
                Platform::Other => "ctrl+shift+i",
            },
            action("answer-waiting"),
        );

        for color in TabColor::ALL.map(Some).into_iter().chain([None]) {
            let name = color.map_or("no-color".to_owned(), |color| {
                format!("color-{}", color.name())
            });
            // A command rather than a bare action, like every other entry of
            // this menu. Seven of them is more rows than the palette wants of
            // any one plugin, and it is still the right trade: somebody who
            // colours tabs has one colour they use, and a name is the only
            // thing they can hang a chord off.
            let title = color.map_or("Remove the tab's colour".to_owned(), |color| {
                format!("Colour the tab {}", color.name())
            });
            host.register_command(action(&name), title, move |workspace, ctx| {
                let Some((tab, _)) = workspace.menu_target() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.handle_action(
                    &WorkspaceAction::Tab(TabAction::SetColor { tab, color }),
                    ctx,
                );
            });
        }

        // The automatic emoji back, as a command: it is the one choice a
        // person who chose one may want from the palette.
        host.register_command(action("no-emoji"), "Use the automatic tab emoji", {
            let rename = self.rename.clone();
            move |workspace, ctx| set_emoji(workspace, &rename, None, ctx)
        });
        // Any emoji, as what the action is *about*: one action for all of
        // them rather than one per cell, since a search can put any of
        // nearly two thousand in the grid. `--action "crook/tabs/set-emoji
        // 🦊"` reaches it too. Something said that is not an emoji does
        // nothing, rather than putting a letter on the row.
        host.register_action(action("set-emoji"), {
            let rename = self.rename.clone();
            move |workspace, ctx| {
                let said = workspace.host().said();
                if !crate::tab::emoji::is_emoji(&said) {
                    return;
                }
                set_emoji(workspace, &rename, TabEmoji::new(&said), ctx);
            }
        });

        host.register_command(
            action("new-group-with-tab"),
            "New group with tab",
            |workspace, ctx| {
                // From the pane whose row was pressed, so the new tab starts
                // where that row says it is working — the directory "Copy
                // working directory" copies — and not wherever its tab has
                // the focus. From the palette it is the focused pane.
                let Some((_, pane)) = workspace.menu_target() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace
                    .handle_action(&WorkspaceAction::Tab(TabAction::NewInGroupFrom(pane)), ctx);
            },
        );

        host.register_command(
            action("copy-pane-title"),
            "Copy pane title",
            |workspace, ctx| {
                let Some(text) = workspace.menu_pane_title() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.clipboard().write(&text);
            },
        );

        // The two things a row's pull request can be asked for, and both about
        // the row the menu is on — or, from the palette, the pane in front of
        // the person. Opening is the chip's own press, here for the density
        // that draws no chip; checking is the one place Crook asks the
        // network about a pull request, through the person's own `gh`, and
        // only when this is pressed. See `crate::forge`.
        host.register_command(
            action("open-pull-request"),
            "Open pull request",
            |workspace, ctx| {
                let Some((pane, _)) = workspace.menu_pane_pull_request() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.open_pull_request(pane);
            },
        );
        host.register_command(
            action("check-pull-request"),
            "Check pull request",
            |workspace, ctx| {
                let Some((pane, _)) = workspace.menu_pane_pull_request() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.check_pull_request(pane, ctx);
            },
        );

        host.register_command(
            action("copy-working-directory"),
            "Copy working directory",
            |workspace, ctx| {
                let Some(directory) = workspace.menu_pane_directory() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.clipboard().write(&directory.to_string_lossy());
            },
        );

        // The third thing the row prints. A block's menu has copied its
        // branch since it had a facts group, and the row under a tab's title
        // has said the branch since there were rows — so the menu that hangs
        // off that row offered the directory the branch was read in and not
        // the branch, which is the one of the two a person pastes into a pull
        // request.
        host.register_command(
            action("copy-git-branch"),
            "Copy git branch",
            |workspace, ctx| {
                let Some(branch) = workspace.menu_pane_branch(ctx) else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.clipboard().write(&branch);
            },
        );

        host.register_command(action("close-tab"), "Close tab", |workspace, ctx| {
            let Some((tab, _)) = workspace.menu_target() else {
                return;
            };
            workspace.close_tab_context_menu(ctx);
            workspace.handle_action(&WorkspaceAction::Tab(TabAction::Close(tab)), ctx);
        });

        // Chrome's other closes, about the tab the menu is on and the panel
        // around it — or, from the palette, the active tab. "Below" and
        // "above" because the list is vertical: Chrome's "to the right" is
        // the same tabs, read in the same order. Pinned tabs stay, as they do
        // there. See `TabStrip::closed_by`.
        for (name, title, close) in [
            (
                "close-other-tabs",
                "Close other tabs",
                TabAction::CloseOthers as fn(TabId) -> TabAction,
            ),
            (
                "close-tabs-below",
                "Close tabs below",
                TabAction::CloseBelow,
            ),
            (
                "close-tabs-above",
                "Close tabs above",
                TabAction::CloseAbove,
            ),
        ] {
            host.register_command(action(name), title, move |workspace, ctx| {
                let Some((tab, _)) = workspace.menu_target() else {
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                workspace.handle_action(&WorkspaceAction::Tab(close(tab)), ctx);
            });
        }

        // The menu itself, by name. Everything *in* it has been a command
        // since this plugin was written, and the popup that holds them was the
        // one thing only a secondary press could reach — so a person who never
        // touches the pointer could run every entry and never see the list
        // they belong to.
        host.register_command(action("open-menu"), "Tab menu", |workspace, ctx| {
            let Some((tab, pane)) = workspace.menu_target() else {
                return;
            };
            // The tabs first, because the popup is drawn by the row it hangs
            // off: asked for from the palette with the settings on screen
            // there would be nowhere to put it, and `open_tab_context_menu`
            // would rightly refuse. Somebody asking for a tab's menu is asking
            // to look at it.
            workspace.handle_action(&WorkspaceAction::ShowSection(None), ctx);
            workspace.handle_action(&TabMenuAction::Open { tab, pane }.into(), ctx);
        });

        // The panel's own menu, on the empty space under the tab list. Named
        // for the same reason: it is the only way to reach "View as: Panes"
        // and the four other options that are not on the settings page.
        host.register_command(
            action("view-options"),
            "Tab panel view options",
            |workspace, ctx| {
                // The tabs first, for the reason "Tab menu" above needs them:
                // this popup hangs off the empty space under the list.
                workspace.handle_action(&WorkspaceAction::ShowSection(None), ctx);
                workspace.handle_action(&OptionsAction::TogglePopup.into(), ctx);
            },
        );

        // The two things a *group* of tabs can be asked, which until now were
        // the chevron and the × on its heading and nothing else. Both resolve
        // the group from the tab the menu is on — or, with no menu, from the
        // active tab — so "fold this away" means the group in front of you.
        for (name, title, fold) in [
            ("toggle-group", "Collapse or expand the tab's group", true),
            ("close-group", "Close every tab in the group", false),
        ] {
            host.register_command(action(name), title, move |workspace, ctx| {
                let Some((tab, _)) = workspace.menu_target() else {
                    return;
                };
                let Some(group) = workspace.tabs().get(tab).and_then(Tab::group) else {
                    // A tab that belongs to no group. Nothing to fold, and
                    // nothing to close that `close-tab` does not already do.
                    return;
                };
                workspace.close_tab_context_menu(ctx);
                let action = if fold {
                    TabAction::ToggleGroup(group)
                } else {
                    TabAction::CloseGroup(group)
                };
                workspace.handle_action(&WorkspaceAction::Tab(action), ctx);
            });
        }

        // The one command here that is about the strip rather than a row of
        // it: go to the next pane that is waiting for a person. A pane, not a
        // tab, because a split can hold two agents and only one of them
        // asked; focusing it activates its tab the way a click on its row
        // does, and looking at it is what answers the request.
        let next_waiting =
            host.register_command(action("next-waiting"), "Next tab waiting for you", {
                |workspace, ctx| {
                    let Some(pane) = next_waiting(workspace) else {
                        return;
                    };
                    workspace.close_tab_context_menu(ctx);
                    // The tabs first, the way "Tab menu" brings them up. From
                    // the settings or the Plugins page the chip is still in
                    // the header, and focusing the pane behind the page
                    // answered the request — its bell cleared, the count went
                    // down — without the pane ever being on screen.
                    workspace.handle_action(&WorkspaceAction::ShowSection(None), ctx);
                    workspace.handle_action(&WorkspaceAction::Tab(TabAction::FocusPane(pane)), ctx);
                }
            });
        // A suggestion, on the same terms as the palette's chord: a person's
        // own file and every one of Crook's own chords win over it. `cmd-j`
        // is nobody's on macOS, and the Shift off it is the one every chord
        // takes there, since bare ctrl-j is a newline to the tty.
        host.suggest_binding(
            match Platform::current() {
                Platform::Mac => "cmd+j",
                Platform::Other => "ctrl+shift+j",
            },
            action("next-waiting"),
        );
        host.contribute(HEADER_LEFT, "waiting", 0, move |workspace, _| {
            Some(waiting_chip(workspace, [answers, next_waiting]))
        });

        // The field every rename is typed into. One, not two: only one of the
        // two entries can be being renamed at a time, and a second field would
        // be a second place the same answer could be kept.
        let field = host.claim_field("rename", {
            let rename = self.rename.clone();
            move |workspace| rename.is_in_its_menu(workspace)
        });

        for (name, title, what) in [
            ("rename-tab", "Rename tab", Renaming::Tab),
            ("rename-pane", "Rename pane", Renaming::Pane),
            ("choose-emoji", "Choose tab emoji\u{2026}", Renaming::Emoji),
        ] {
            let rename = self.rename.clone();
            let field = field.clone();
            host.register_command(action(name), title, move |workspace, ctx| {
                let Some((tab, pane)) = workspace.menu_target() else {
                    return;
                };
                // The field is a row of the menu and has nowhere else to be
                // drawn, so from the palette or a chord the menu comes up
                // first, on the row being looked at — the way "Why this
                // status" brings it up. A rename started with no menu round
                // it took the keyboard into a field nobody could see.
                if !workspace.tab_context_menu().is_open() {
                    workspace.handle_action(&WorkspaceAction::ShowSection(None), ctx);
                    workspace.handle_action(&TabMenuAction::Open { tab, pane }.into(), ctx);
                }
                // Refused where the panel is not drawing that row — the
                // column hidden, the tab folded into its group, the row
                // filtered out by the search — and then there is nothing to
                // type in. See `Workspace::panel_draws_row`.
                let Some(menu) = open_menu(workspace) else {
                    return;
                };
                let Some(current) = current_name(workspace, what) else {
                    return;
                };
                // Selected, not just filled: the name is almost always being
                // replaced rather than edited, so the first letter typed
                // should be the new name's first letter. The worktree
                // creator's branch field opens the same way.
                field.edit(|editor| {
                    editor.set_text(&current);
                    editor.select_all();
                });
                rename.begin(what, menu, current);
                workspace.sync_input_keys();
                ctx.notify();
            });
        }

        // Neither of these is a command. A palette row that put the keyboard
        // into a field behind the palette would be a row nobody could use, and
        // a chord for "stop renaming" is a chord for a state that only exists
        // while a field already has every key.
        host.register_action(action("commit-rename"), {
            let rename = self.rename.clone();
            let field = field.clone();
            move |workspace, ctx| {
                let Some((what, opened)) = rename.end() else {
                    return;
                };
                let typed = field.editor().text().trim().to_owned();
                // Enter on the name the field opened with is no rename. That
                // name is often not a person's at all — an agent's title, the
                // running command, `agent 1` — and keeping it as one froze the
                // row on it: a person's name outranks every later one an
                // agent chooses, so the row stopped following its agent.
                if typed == opened.trim() {
                    workspace.close_tab_context_menu(ctx);
                    return;
                }
                if what == Renaming::Emoji {
                    // The field takes a paste and a search. An emptied field
                    // is the automatic emoji back; a pasted emoji is that
                    // emoji; words are the first emoji the grid shows for
                    // them — the one Enter is understood to mean — and words
                    // that find none change nothing.
                    let emoji = if typed.is_empty() {
                        None
                    } else if crate::tab::emoji::is_emoji(&typed) {
                        TabEmoji::new(&typed)
                    } else {
                        let Some(first) = crate::tab::emoji::search(&typed, 1).first().copied()
                        else {
                            workspace.close_tab_context_menu(ctx);
                            return;
                        };
                        TabEmoji::new(first)
                    };
                    if let Some((tab, _)) = workspace.menu_target() {
                        workspace.close_tab_context_menu(ctx);
                        workspace.handle_action(
                            &WorkspaceAction::Tab(TabAction::SetEmoji { tab, emoji }),
                            ctx,
                        );
                    }
                    return;
                }
                // An emptied field is "put back the name I started with",
                // which is what `None` means everywhere this reaches.
                let name = (!typed.is_empty()).then_some(typed);
                match (what, workspace.menu_target()) {
                    (Renaming::Tab, Some((tab, _))) => workspace.rename_tab(tab, name, ctx),
                    (Renaming::Pane, Some((_, pane))) => workspace.rename_pane(pane, name, ctx),
                    (Renaming::Emoji, _) => {}
                    (_, None) => {}
                }
                workspace.close_tab_context_menu(ctx);
            }
        });

        host.register_action(action("cancel-rename"), {
            let rename = self.rename.clone();
            move |workspace, ctx| {
                if rename.end().is_none() {
                    return;
                }
                // Back to the menu rather than out of it: Escape is one step
                // back, which is the rule the worktree submenu follows and the
                // one a person has already been taught by it.
                workspace.sync_input_keys();
                ctx.notify();
            }
        });

        // Enter and Escape, while a rename is being typed. A surface rather
        // than bindings, because these two keys belong to whatever is in front
        // of a person and this is only in front of them sometimes. Inside the
        // menu, because that is where the field is: the menu closing by any
        // path but these two keys ends the rename, rather than leaving them
        // claimed for a field nobody can see.
        let showing = host.claim_surface_inside(
            |keystroke| {
                if !keystroke.modifiers.is_empty() {
                    return None;
                }
                match keystroke.key.as_str() {
                    "enter" => Some(action("commit-rename")),
                    "escape" => Some(action("cancel-rename")),
                    _ => None,
                }
            },
            {
                let rename = self.rename.clone();
                move |workspace| rename.is_in_its_menu(workspace)
            },
            {
                let rename = self.rename.clone();
                move || {
                    rename.end();
                }
            },
        );
        *self.rename.surface.borrow_mut() = Some(showing);

        // Warp's grouping, band for band. Band 0: whether it stays put.
        // Band 1: what it is *with*. Band 2: what it says, copied. Band 3:
        // what it is called. Band 4: it goes away, alone — so the pointer on
        // its way down has a hairline to stop at before the one entry here
        // that cannot be undone. Band 5 is the worktree menu's.
        pin_entry(host, 0);
        // Beside the pin rather than in a band of its own: both are a flag a
        // person puts on a row about how it stands in the panel, and both
        // rows say which way they will flip it.
        mark_entry(host, 1);
        mute_entry(host, 1);
        // Under the two flags, because it is the row's own state read out:
        // what the dot says and who set it, and whether either flag did. A
        // submenu's row — a chevron, lit while the panel is up — since
        // pressing it opens something rather than doing something.
        host.contribute(
            TAB_MENU_ENTRIES,
            "explain-status",
            2,
            move |workspace, _| {
                Some(submenu_entry(
                    workspace,
                    "crook/tabs/explain-status",
                    "Why this status",
                    workspace.tab_context_menu().is_explaining(),
                    WorkspaceAction::Run(explains),
                ))
            },
        );
        // Beside "Why this status", which says what the row's agent is
        // asking, and only on a row whose agent's hook is waiting on a
        // question: a row that offered to answer nothing would be a dead end
        // on every other row.
        host.contribute(
            TAB_MENU_ENTRIES,
            "answer-waiting",
            3,
            move |workspace, _| {
                let (_, pane) = workspace.menu_target()?;
                workspace.pane_is_asking(pane).then(|| {
                    entry(
                        workspace,
                        "crook/tabs/answer-waiting",
                        "Answer\u{2026}",
                        WorkspaceAction::Run(answers),
                    )
                })
            },
        );
        contribute(host, "new-group-with-tab", 100, |workspace, _| {
            workspace.menu_target().is_some()
        });
        contribute(host, "copy-pane-title", 200, |workspace, _| {
            workspace.menu_pane_title().is_some()
        });
        contribute(host, "copy-working-directory", 201, |workspace, _| {
            workspace.menu_pane_directory().is_some()
        });
        // Inert rather than absent outside a repository, the way the block
        // menu's is: a row that comes and goes moves everything under it, and
        // a person reaching for "Rename tab" by position would find it in
        // different places on different tabs.
        contribute(host, "copy-git-branch", 202, |workspace, app| {
            workspace.menu_pane_branch(app).is_some()
        });
        // Beside the branch it belongs to, and there only while there is a
        // pull request: most panes never have one, and a pair of rows that
        // could never be pressed on them would be the menu's longest dead
        // end. The worktree entry is absent outside a repository by the same
        // rule.
        pull_request_entries(host, 203);
        rename_entry(host, "rename-tab", 300, Renaming::Tab, &self.rename, &field);
        rename_entry(
            host,
            "rename-pane",
            301,
            Renaming::Pane,
            &self.rename,
            &field,
        );
        rename_entry(
            host,
            "choose-emoji",
            302,
            Renaming::Emoji,
            &self.rename,
            &field,
        );
        emoji_grid(host, 303, &self.rename, &field);
        contribute(host, "close-tab", 400, |workspace, _| {
            workspace.menu_target().is_some()
        });
        // In the band "Close tab" leads, the way Chrome keeps its closes
        // together. Inert rather than absent when there is nothing for one to
        // take — the bottom tab has nothing below it — for the reason the
        // branch's row is: a menu whose rows came and went by tab would put
        // "Close tab" in a different place on each.
        for (order, name, close) in [
            (
                401,
                "close-other-tabs",
                TabAction::CloseOthers as fn(TabId) -> TabAction,
            ),
            (402, "close-tabs-below", TabAction::CloseBelow),
            (403, "close-tabs-above", TabAction::CloseAbove),
        ] {
            contribute(host, name, order, move |workspace, _| {
                workspace
                    .menu_target()
                    .is_some_and(|(tab, _)| !workspace.tabs().closed_by(close(tab)).is_empty())
            });
        }
        // Band 6, under the worktree menu's 5: the swatches are the foot of
        // Warp's menu, and they are the one entry that is not a sentence.
        swatch_row(host, 600);

        Ok(())
    }
}

/// Built once and leaked, because a manifest outlives everything that reads it
/// and `PluginId` cannot be constructed in a `const`.
/// Contributes one entry that runs this plugin's action of the same name.
///
/// The label is the command's own title, read back off the host rather than
/// written twice: the palette and the menu say the same words about the same
/// action because there is one place the words are.
///
/// `live` decides whether the row can be pressed. These four are about the tab
/// the menu is on and a tab always has them, so a false answer draws an *inert*
/// row rather than none — a directory the shell has not reported yet is a copy
/// that cannot happen this frame, not a menu with a hole in it.
fn contribute(
    host: &mut Host,
    name: &'static str,
    order: i32,
    live: impl Fn(&Workspace, &AppContext) -> bool + 'static,
) {
    let label = host.title_of(&action(name)).unwrap_or(name).to_owned();
    let id = host.action(&action(name));
    let key = format!("crook/tabs/{name}");

    host.contribute(TAB_MENU_ENTRIES, name, order, move |workspace, app| {
        let Some(id) = id.filter(|_| live(workspace, app)) else {
            return Some(inert_entry(workspace, &key, label.clone()));
        };
        Some(entry(
            workspace,
            &key,
            label.clone(),
            WorkspaceAction::Run(id),
        ))
    });
}

/// Contributes "Open pull request" and "Check pull request", at `order` and
/// the one after it, on a row whose agent has said which pull request its
/// work is.
///
/// Checking is inert while a check is out, and says so: a second `gh` asked
/// the same question before the first has answered would come home to
/// overwrite it with the same thing, and a live row that did nothing would
/// be a press that looked lost.
fn pull_request_entries(host: &mut Host, order: i32) {
    let open = host.action(&action("open-pull-request"));
    host.contribute(
        TAB_MENU_ENTRIES,
        "open-pull-request",
        order,
        move |workspace, _| {
            workspace.menu_pane_pull_request()?;
            let key = "crook/tabs/open-pull-request";
            Some(match open {
                Some(id) => entry(
                    workspace,
                    key,
                    "Open pull request",
                    WorkspaceAction::Run(id),
                ),
                None => inert_entry(workspace, key, "Open pull request"),
            })
        },
    );

    let check = host.action(&action("check-pull-request"));
    host.contribute(
        TAB_MENU_ENTRIES,
        "check-pull-request",
        order + 1,
        move |workspace, _| {
            let (_, pull_request) = workspace.menu_pane_pull_request()?;
            let key = "crook/tabs/check-pull-request";
            let asking = pull_request.check == Some(crate::tab::PullRequestCheck::Asking);
            Some(match check.filter(|_| !asking) {
                Some(id) => entry(
                    workspace,
                    key,
                    "Check pull request",
                    WorkspaceAction::Run(id),
                ),
                None if asking => inert_entry(workspace, key, "Checking pull request\u{2026}"),
                None => inert_entry(workspace, key, "Check pull request"),
            })
        },
    );
}

/// Contributes the entry that pins, which is the one entry whose *label*
/// changes.
///
/// It says what pressing it will do rather than what is true, which is the
/// only way one row can serve both states: "Unpin tab" on a pinned tab is a
/// promise, and "Pinned" would be a label a person has to work out the verb
/// for.
fn pin_entry(host: &mut Host, order: i32) {
    let id = host.action(&action("pin-tab"));

    host.contribute(TAB_MENU_ENTRIES, "pin-tab", order, move |workspace, _| {
        let key = "crook/tabs/pin-tab";
        let pinned = workspace
            .menu_target()
            .and_then(|(tab, _)| workspace.tabs().get(tab))
            .map(crate::tab::Tab::is_pinned);
        Some(match (pinned, id) {
            (Some(pinned), Some(id)) => entry(
                workspace,
                key,
                if pinned { "Unpin tab" } else { "Pin tab" },
                WorkspaceAction::Run(id),
            ),
            _ => inert_entry(workspace, key, "Pin tab"),
        })
    });
}

/// Contributes the entry that marks a row as waiting, the other one whose
/// label changes.
///
/// "Clear waiting" whenever the row is asking for a look, whichever of the
/// person or a bell asked: the label says what pressing it does, and what it
/// does is the same in both cases. An agent's own question is not the row's
/// asking, so a tab whose agent says it needs input still offers to mark —
/// and clearing never answers for the agent.
fn mark_entry(host: &mut Host, order: i32) {
    let id = host.action(&action("mark-waiting"));

    host.contribute(
        TAB_MENU_ENTRIES,
        "mark-waiting",
        order,
        move |workspace, _| {
            let key = "crook/tabs/mark-waiting";
            let label = workspace
                .menu_target()
                .and_then(|(_, pane)| workspace.tabs().pane(pane))
                .map(|pane| waiting_entry_label(pane.session()));
            Some(match (label, id) {
                (Some(label), Some(id)) => entry(workspace, key, label, WorkspaceAction::Run(id)),
                _ => inert_entry(workspace, key, "Mark as waiting"),
            })
        },
    );
}

/// Contributes the entry that mutes a row, the third whose label changes:
/// "Mute" on a row that still calls, "Unmute" on one that does not.
fn mute_entry(host: &mut Host, order: i32) {
    let id = host.action(&action("mute"));

    host.contribute(TAB_MENU_ENTRIES, "mute", order, move |workspace, _| {
        let key = "crook/tabs/mute";
        let muted = workspace
            .menu_target()
            .and_then(|(_, pane)| workspace.tabs().pane(pane))
            .map(|pane| pane.session().muted);
        Some(match (muted, id) {
            (Some(muted), Some(id)) => entry(
                workspace,
                key,
                if muted { "Unmute" } else { "Mute" },
                WorkspaceAction::Run(id),
            ),
            _ => inert_entry(workspace, key, "Mute"),
        })
    });
}

/// Contributes the row of colour swatches at the foot of the menu.
fn swatch_row(host: &mut Host, order: i32) {
    let none = host.action(&action("no-color"));
    let colors: Vec<(TabColor, Option<ActionId>)> = TabColor::ALL
        .into_iter()
        .map(|color| {
            (
                color,
                host.action(&action(&format!("color-{}", color.name()))),
            )
        })
        .collect();

    host.contribute(TAB_MENU_ENTRIES, "color", order, move |workspace, _| {
        // A menu that is open on no tab has no colour to show as chosen, and
        // nothing to draw: `None` is the whole entry gone rather than a row of
        // swatches none of which is lit.
        let chosen = workspace
            .menu_target()
            .and_then(|(tab, _)| workspace.tabs().get(tab))
            .map(crate::tab::Tab::color)?;

        // The one that takes a colour off leads, which is Warp's order and the
        // right one: it is the state a tab starts in.
        let mut swatches = vec![(
            "crook/tabs/no-color".to_owned(),
            None,
            chosen.is_none(),
            match none {
                Some(id) => WorkspaceAction::Run(id),
                None => return None,
            },
        )];
        for (color, id) in &colors {
            let Some(id) = id else {
                continue;
            };
            swatches.push((
                format!("crook/tabs/color-{}", color.name()),
                Some(theme().terminal.bright[color.index()]),
                chosen == Some(*color),
                WorkspaceAction::Run(*id),
            ));
        }
        Some(swatch_entry(workspace, swatches))
    });
}

/// The emoji a person is offered in a tab's menu, after the automatic one.
///
/// Thirty-one, so that with the automatic one they are four rows of
/// [`EMOJI_COLUMNS`]. Work first — what a tab is *for* — and then creatures
/// and things to tell checkouts apart by. Every one is a single code point
/// with an emoji presentation of its own, for the reasons the emoji plugin's
/// table gives: no variation selector a font may ignore, no join a shaper may
/// fail. Anything else can be typed or pasted into the field above the grid.
pub(crate) const EMOJI_PICKS: [&str; 31] = [
    "\u{1f680}", // rocket
    "\u{1f41b}", // bug
    "\u{1f525}", // fire
    "\u{26a1}",  // high voltage
    "\u{2728}",  // sparkles
    "\u{1f9ea}", // test tube
    "\u{1f527}", // wrench
    "\u{1f4e6}", // package
    "\u{1f4da}", // books
    "\u{1f4dd}", // memo
    "\u{1f3af}", // bullseye
    "\u{1f4a1}", // light bulb
    "\u{1f512}", // lock
    "\u{1f310}", // globe with meridians
    "\u{1f916}", // robot
    "\u{1f419}", // octopus
    "\u{1f98a}", // fox
    "\u{1f422}", // turtle
    "\u{1f989}", // owl
    "\u{1f41d}", // honeybee
    "\u{1f433}", // whale
    "\u{1f984}", // unicorn
    "\u{1f438}", // frog
    "\u{1f34e}", // red apple
    "\u{1f34b}", // lemon
    "\u{1f95d}", // kiwi
    "\u{1f335}", // cactus
    "\u{1f33b}", // sunflower
    "\u{1f344}", // mushroom
    "\u{1f3b8}", // guitar
    "\u{1f9e9}", // puzzle piece
];

/// Gives the menu's tab `emoji`, or the automatic one back, and closes the
/// menu — from a cell of the grid, or from the palette.
fn set_emoji(
    workspace: &mut Workspace,
    rename: &Rename,
    emoji: Option<TabEmoji>,
    ctx: &mut ViewContext<Workspace>,
) {
    let Some((tab, _)) = workspace.menu_target() else {
        return;
    };
    // A cell pressed while the field above it has the keyboard: the field
    // is given up rather than left claiming Enter for a menu that is going.
    rename.end();
    workspace.close_tab_context_menu(ctx);
    workspace.handle_action(
        &WorkspaceAction::Tab(TabAction::SetEmoji { tab, emoji }),
        ctx,
    );
}

/// How many emoji a search shows at most: five rows of the grid, one more
/// than the picks take, so the menu grows by a row rather than by a page.
pub(crate) const EMOJI_FOUND: usize = 5 * EMOJI_COLUMNS;

/// Contributes the grid under the emoji field, while that field is showing.
///
/// Only then: the menu is a list of sentences, and four rows of pictures in
/// it on every right-click would make it a picker with a menu attached.
///
/// What the grid holds follows the field. Empty, it is the automatic one and
/// [`EMOJI_PICKS`]; words, it is what the whole of Unicode's table has for
/// them; an emoji pasted, it is that emoji, so a click or Enter takes it.
fn emoji_grid(host: &mut Host, order: i32, rename: &Rc<Rename>, field: &TextInput) {
    let none = host.action(&action("no-emoji"));
    debug_assert_eq!((EMOJI_PICKS.len() + 1) % EMOJI_COLUMNS, 0);
    let rename = rename.clone();
    let field = field.clone();

    host.contribute(
        TAB_MENU_ENTRIES,
        "emoji-grid",
        order,
        move |workspace, _| {
            if rename.what() != Some(Renaming::Emoji) {
                return None;
            }
            let chosen = workspace
                .menu_target()
                .and_then(|(tab, _)| workspace.tabs().get(tab))
                .map(Tab::emoji)?;
            let typed = field.editor().text().trim().to_owned();
            let mut cells = Vec::new();
            let shown: Vec<String> = if typed.is_empty() {
                cells.push((
                    "crook/tabs/no-emoji".to_owned(),
                    None,
                    chosen.is_none(),
                    WorkspaceAction::Run(none?),
                ));
                EMOJI_PICKS.iter().map(|pick| (*pick).to_owned()).collect()
            } else if crate::tab::emoji::is_emoji(&typed) {
                TabEmoji::new(&typed)
                    .map(|emoji| emoji.as_str().to_owned())
                    .into_iter()
                    .collect()
            } else {
                crate::tab::emoji::search(&typed, EMOJI_FOUND)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            };
            if shown.is_empty() && cells.is_empty() {
                return Some(inert_entry(
                    workspace,
                    "crook/tabs/emoji-none-found",
                    "No emoji is called that",
                ));
            }
            let set = action("set-emoji");
            for (index, emoji) in shown.into_iter().enumerate() {
                let Some(press) = workspace.run_about(&set, &emoji) else {
                    continue;
                };
                // Keyed by place, not by emoji: the menu keeps a mouse state
                // per key, and a search can show any of two thousand.
                let is_chosen = chosen.is_some_and(|chosen| chosen.as_str() == emoji);
                cells.push((
                    format!("crook/tabs/emoji-cell-{index}"),
                    Some(emoji),
                    is_chosen,
                    press,
                ));
            }
            Some(emoji_grid_entry(workspace, cells))
        },
    );
}

/// Contributes one of the entries that can turn into a field.
///
/// The row draws itself as a label until this is what is being renamed, and as
/// the field from then on — in place, in the column the entry was pressed in.
/// A dialog somewhere else would have to say which tab it was about; a row
/// that became a box does not.
fn rename_entry(
    host: &mut Host,
    name: &'static str,
    order: i32,
    what: Renaming,
    rename: &Rc<Rename>,
    field: &TextInput,
) {
    let label = host.title_of(&action(name)).unwrap_or(name).to_owned();
    let id = host.action(&action(name));
    let key = format!("crook/tabs/{name}");
    let rename = rename.clone();
    let field = field.clone();

    host.contribute(TAB_MENU_ENTRIES, name, order, move |workspace, _| {
        if rename.what() == Some(what) {
            let placeholder = match what {
                Renaming::Emoji => EMOJI_PLACEHOLDER,
                Renaming::Tab | Renaming::Pane => RENAME_PLACEHOLDER,
            };
            return Some(field_entry(workspace, &key, &field, placeholder));
        }
        // Inert while the *other* one is being typed into, rather than absent:
        // a menu that reflowed under the field a person is typing in would
        // move the field.
        let Some(id) = id.filter(|_| rename.what().is_none()) else {
            return Some(inert_entry(workspace, &key, label.clone()));
        };
        if current_name(workspace, what).is_none() {
            return Some(inert_entry(workspace, &key, label.clone()));
        }
        Some(entry(
            workspace,
            &key,
            label.clone(),
            WorkspaceAction::Run(id),
        ))
    });
}

/// `crook/tabs/<name>`.
/// The pane the "next waiting" chord goes to: the first one after the active
/// tab, in the panel's order and round the end of it, that is waiting for a
/// person — or `None` when nothing is.
///
/// The panel's order rather than most-recent-first, because a person working
/// down a list of agents wants the list's order back: the chord pressed
/// three times visits three tabs and not the same two in turn.
///
/// A pane with no question held comes before one with a question held, in
/// that order. The header counts the two apart — a question is "to answer",
/// and its press opens the list it is answered from — so "1 waiting" pressed
/// beside "2 to answer" has to land on the one pane that is waiting for some
/// other reason, and not on whichever asking pane came first. The chord
/// visits the asking panes as well, once the others have been looked at:
/// looking at a pane is what stops it waiting.
pub fn next_waiting(workspace: &Workspace) -> Option<PaneId> {
    let strip = workspace.tabs();
    let looking = workspace.looking_at();
    let panes: Vec<(TabId, PaneId, bool)> = strip
        .panes()
        .map(|(tab, pane)| {
            let waiting = pane.session().is_waiting(looking == Some(pane.id()));
            (tab, pane.id(), waiting)
        })
        .collect();
    let after_active = panes
        .iter()
        .rposition(|(tab, _, _)| strip.is_active(*tab))
        .map_or(0, |index| index + 1);
    let in_order = || {
        panes
            .iter()
            .cycle()
            .skip(after_active)
            .take(panes.len())
            .filter(|(_, _, waiting)| *waiting)
            .map(|(_, pane, _)| *pane)
    };
    in_order()
        .find(|pane| !holds_a_question(workspace, *pane))
        .or_else(|| in_order().next())
}

/// What the row menu's waiting entry is called for `session`: the one entry
/// that takes back whatever the row is asking for, or marks a row that asks
/// for nothing.
///
/// Three names because the row says three things. A row with news on it is
/// unread, and "Clear waiting" on a row that is not amber names a state the
/// person cannot see. What the agent itself is asking is none of the three:
/// the menu does not answer it, so a row only the agent holds amber is
/// offered a mark like any other.
pub fn waiting_entry_label(session: &crate::tab::AgentSession) -> &'static str {
    if session.marked {
        "Clear waiting"
    } else if session.attention.is_some() {
        "Mark as read"
    } else {
        "Mark as waiting"
    }
}

/// Whether a question an agent's hook asked is held in `pane`: the panes the
/// header's "to answer" speaks for.
fn holds_a_question(workspace: &Workspace, pane: PaneId) -> bool {
    workspace.asks().live().any(|ask| ask.pane == pane)
}

/// How many panes are waiting for a person, which is the number on the chip
/// and in front of the window's title.
///
/// Off the workspace rather than the strip, because whether a pane is being
/// looked at is not the strip's to know: the pane with the keyboard in a
/// window behind another is waiting like any other. See
/// [`Workspace::looking_at`].
pub fn waiting_count(workspace: &Workspace) -> usize {
    let looking = workspace.looking_at();
    workspace
        .tabs()
        .panes()
        .filter(|(_, pane)| pane.session().is_waiting(looking == Some(pane.id())))
        .count()
}

/// How many panes are waiting for a person for some reason other than a
/// question held in them, which is the number on the chip's "waiting".
///
/// The same panes as [`waiting_count`], less the ones [`to_answer_count`]
/// already speaks for and the ones [`unread_count`] does. A question held in
/// a pane makes it waiting as well, so counted whole the two halves named
/// the same agents twice — three questions in three tabs read "3 to answer"
/// and "3 waiting", which looks like six things to do and is three. What is
/// left is what the questions do not cover: a pane marked as waiting, an
/// agent that stopped to ask in its own words.
pub fn waiting_beyond_questions(workspace: &Workspace) -> usize {
    let looking = workspace.looking_at();
    workspace
        .tabs()
        .panes()
        .filter(|(_, pane)| {
            pane.session().is_asking(looking == Some(pane.id()))
                && !holds_a_question(workspace, pane.id())
        })
        .count()
}

/// How many panes have something in them nobody has seen and are asking for
/// nothing, which is the number on the chip's "unread": an agent that
/// finished or failed, a bell, a notification. See
/// [`AgentSession::is_unread`](crate::tab::AgentSession::is_unread).
pub fn unread_count(workspace: &Workspace) -> usize {
    let looking = workspace.looking_at();
    workspace
        .tabs()
        .panes()
        .filter(|(_, pane)| {
            pane.session().is_unread_aloud(looking == Some(pane.id()))
                && !holds_a_question(workspace, pane.id())
        })
        .count()
}

/// What a folded group's heading says for the rows it is hiding.
///
/// herdr rolls an agent's state up to the tab and the workspace for the same
/// reason this exists: a collapsed group has taken its members off the
/// panel, and the amber wash on a row nobody can see is a request nobody
/// sees. The fields are the things a row shows separately — the wash is
/// [`AgentSession::is_asking`](crate::tab::AgentSession::is_asking) for any
/// member, the mark is the worst status among them, and the badge is how
/// many of them have something unread — so the heading can say exactly what
/// its rows would have said.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct GroupRollup {
    /// The worst status among the members, by [`severity`].
    pub status: AgentStatus,
    /// Whether any member is asking the person who is not looking at it.
    pub waiting: bool,
    /// How many members have something unread and ask for nothing: see
    /// [`AgentSession::is_unread`](crate::tab::AgentSession::is_unread).
    pub unread: usize,
}

/// The order a heading tells the states in: the one that needs a person
/// outranks the one that needs nobody, and a stopped agent outranks a working
/// one. Not `AgentStatus`'s declaration order, which lists the two stopped
/// states the other way round.
fn severity(status: AgentStatus) -> u8 {
    match status {
        AgentStatus::Idle => 0,
        AgentStatus::Running => 1,
        AgentStatus::Failed => 2,
        AgentStatus::NeedsInput => 3,
    }
}

/// The worst of a group's members, or `None` for a group with no panes.
///
/// An asking pane counts as needing input, which is what its own dot says.
/// A pane with only news in it keeps its own status: a finished agent is
/// idle, and the heading counts it in [`GroupRollup::unread`] instead.
pub fn group_rollup(workspace: &Workspace, group: GroupId) -> Option<GroupRollup> {
    let looking = workspace.looking_at();
    workspace
        .tabs()
        .members(group)
        .flat_map(|tab| tab.panes().iter())
        .map(|pane| {
            let active = looking == Some(pane.id());
            let waiting = pane.session().is_asking(active);
            GroupRollup {
                status: if waiting {
                    AgentStatus::NeedsInput
                } else {
                    pane.status()
                },
                waiting,
                unread: usize::from(pane.session().is_unread_aloud(active)),
            }
        })
        .reduce(|worst, next| GroupRollup {
            status: if severity(next.status) > severity(worst.status) {
                next.status
            } else {
                worst.status
            },
            waiting: worst.waiting || next.waiting,
            unread: worst.unread + next.unread,
        })
}

/// How many questions agents' hooks are waiting on in this window, which is
/// the number on the chip's "to answer".
///
/// Off the window's registry of questions, and not
/// [`AgentSession::is_waiting`](crate::tab::AgentSession::is_waiting): a
/// question asked in the pane being looked at is still a question nobody has
/// answered. Every one held counts, read-only ones too — the list the press
/// opens shows them, saying so.
pub fn to_answer_count(workspace: &Workspace) -> usize {
    workspace.asks().live().count()
}

/// The chip in the header: the questions held, whose press opens the list
/// of them — or the card, when there is one — and after it the panes waiting
/// for any other reason, whose press goes to the next one. Each half is there
/// only while it has something to count, and the chip is nothing at all while
/// neither has: a count of zero is not information.
///
/// Two halves and not one, because they are two different things to do. A
/// question is answered from the list, without leaving the pane in front of
/// you; a bell or a pane marked as waiting is only answered by going to look
/// at it. They count no pane twice — see [`waiting_beyond_questions`] — and
/// each wears its own mark, the question's circled question mark and the
/// bell, so that side by side they read as two kinds of thing rather than one
/// number said twice.
///
/// "To answer" first, because a half turning up shifts the one after it: a
/// press aimed at where "to answer" was must not land on "N waiting", which
/// hands the keyboard to a pane whose agent's dialog may be up with Yes as
/// its default. And neither half takes a press for a second after the chip
/// changes shape; see `workspace::header_chip`.
///
/// `go` is the two halves' actions, "to answer" first.
fn waiting_chip(workspace: &Workspace, go: [ActionId; 2]) -> Box<dyn Element> {
    let waiting = waiting_beyond_questions(workspace);
    let asked = to_answer_count(workspace);
    let unread = unread_count(workspace);
    let (live, [asked_hover, waiting_hover, unread_hover]) = workspace
        .header_chip()
        .lay_out([asked, waiting, unread], std::time::Instant::now());
    if waiting == 0 && asked == 0 && unread == 0 {
        return Empty::new().finish();
    }
    let ui = workspace.fonts().ui;
    let [answers, next] = go;
    let mut chip = Flex::row()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_spacing(WAITING_GAP);
    if asked > 0 {
        chip.add_child(pill(
            asked_hover,
            Lucide::CircleQuestionMark,
            theme().usage_high,
            format!("{asked} to answer"),
            live.then_some(vec![WorkspaceAction::Run(answers)]),
            ui,
        ));
    }
    if waiting > 0 {
        // The pane it focuses may be an agent's with its dialog up, and the
        // keys after a press are kept from it as after the card's Go to.
        chip.add_child(pill(
            waiting_hover,
            Lucide::Bell,
            theme().usage_high,
            format!("{waiting} waiting"),
            live.then_some(vec![WorkspaceAction::Run(next), AskAction::HoldKeys.into()]),
            ui,
        ));
    }
    if unread > 0 {
        // Last and quiet: news that asks for nothing, in the colour of the
        // badge its rows wear and not the amber of the two before it. The
        // same press as "waiting": the next pane to look at, in the panel's
        // order — see `next_waiting`.
        chip.add_child(pill(
            unread_hover,
            Lucide::Circle,
            theme().accent,
            format!("{unread} unread"),
            live.then_some(vec![WorkspaceAction::Run(next), AskAction::HoldKeys.into()]),
            ui,
        ));
    }
    chip.finish()
}

/// One half of the chip: a count, with `mark` before it, that dispatches
/// `go` in turn when pressed — or, with none, is drawn unlit under the
/// pointer and has no handler.
fn pill(
    hover: MouseStateHandle,
    mark: Lucide,
    mark_color: Color,
    label: String,
    go: Option<Vec<WorkspaceAction>>,
    ui: FamilyId,
) -> Box<dyn Element> {
    let live = go.is_some();
    let drawn = Hoverable::new(hover, move |mouse| {
        let ground = if live && mouse.is_hovered() {
            theme().overlay_2
        } else {
            theme().overlay_1
        };
        let mut row = Flex::row()
            .with_main_axis_size(MainAxisSize::Min)
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(WAITING_GAP);
        row.add_child(
            Icon::new(mark, WAITING_ICON)
                .with_color(mark_color)
                .finish(),
        );
        row.add_child(
            Text::new(label.clone(), ui, WAITING_TEXT)
                .with_color(theme().text_primary)
                .finish(),
        );
        Container::new(row.finish())
            .with_background_color(ground)
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(WAITING_RADIUS)))
            .with_padding(Padding {
                top: 3.,
                bottom: 3.,
                left: 8.,
                right: 9.,
            })
            .finish()
    });
    match go {
        Some(go) => drawn
            .on_click(move |_, ctx, _| {
                for action in &go {
                    ctx.dispatch_typed_action(*action);
                }
            })
            .finish(),
        None => drawn.finish(),
    }
}

/// The chip's type, the same size as a row's chips in the panel.
const WAITING_TEXT: f32 = crate::style::text::CAPTION;
/// Its marks, a little larger than the type beside them so the two read as
/// one line.
const WAITING_ICON: f32 = 13.;
/// The air between a mark and its count, and between the two halves.
const WAITING_GAP: f32 = 5.;
/// The corner the chip is cut to, which is the one a row's chips use.
const WAITING_RADIUS: f32 = crate::style::radius::SMALL;

fn action(name: &str) -> ActionName {
    ActionName::parse(&format!("crook/tabs/{name}")).expect("a name built from a literal")
}

/// Built once and leaked; see `header::manifest`.
fn manifest() -> &'static Manifest {
    static MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    MANIFEST.get_or_init(|| Manifest {
        schema: Manifest::SCHEMA,
        id: PluginId::parse("crook/tabs").expect("a literal that parses"),
        name: "Tabs",
        description: "The rows down the left edge, what may be pinned to the front of one, and the menu a tab opens.",
        version: env!("CARGO_PKG_VERSION"),
        tier: Tier::Native,
        capabilities: &[],
    })
}

/// The mark at the head of one row, with whatever is on its corner.
pub fn mark(workspace: &Workspace, row: &TabRow<'_>, app: &AppContext) -> Box<dyn Element> {
    let host = workspace.host();
    // A person's emoji first: choosing one is overruling whatever would have
    // been drawn, a plugin's mark included, so the slot is not even asked.
    let chosen = workspace
        .tabs()
        .get(row.tab)
        .and_then(crate::tab::Tab::emoji)
        .map(|emoji| chosen_emoji(workspace, emoji));
    let taken = chosen.or_else(|| {
        host.rows()
            .one(TAB_ROW_MARK, |build| build(workspace, row, app))
            .flatten()
    });
    let plugin_drew_the_face = taken.is_some();
    let face = taken.unwrap_or_else(|| status_mark(workspace, row.status));

    let mut stack = Stack::new().with_child(Align::new(face).finish());
    // A plugin that took the mark took the status with it — an emoji says
    // nothing about whether the agent behind it is working — so the status
    // comes back as a pip on the top corner, the one the badges leave free.
    if plugin_drew_the_face && row.status != AgentStatus::Idle {
        stack.add_child(
            Align::new(status_pip(workspace, row.status))
                .top_right()
                .finish(),
        );
    }
    // A plugin's badge first, then the zoom's: the corner is one thing at a
    // time, and a plugin that took it has said something about the row that
    // outlives a keystroke.
    let badge = host
        .rows()
        .one(TAB_ROW_BADGE, |build| build(workspace, row, app))
        .flatten()
        .or_else(|| zoom_badge(workspace, row));
    if let Some(badge) = badge {
        stack.add_child(Align::new(ringed(badge)).bottom_right().finish());
    }

    ConstrainedBox::new(stack.finish())
        // Reserved whole, in both densities, so every row's text starts at the
        // same x however tall the row is.
        .with_width(MARK_SIZE)
        .with_height(MARK_SIZE)
        .finish()
}

/// A person's emoji, at the size a plugin's text mark is drawn at.
///
/// The same size and font as the emoji plugin's `Size::Body` in this slot, so
/// a tab whose emoji was chosen sits in a list of automatic ones without
/// standing out from them.
fn chosen_emoji(workspace: &Workspace, emoji: TabEmoji) -> Box<dyn Element> {
    Text::new(
        emoji.as_str().to_owned(),
        workspace.fonts().ui,
        EMOJI_MARK_SIZE,
    )
    .with_color(theme().text_primary)
    .finish()
}

/// What `Size::Body` is in the mark slot — see `plugins::wasm::render`.
const EMOJI_MARK_SIZE: f32 = 16.;

/// The host's own mark for a status: the disc, or the glyph the Appearance
/// page asked for instead.
///
/// What a row gets when no plugin took [`TAB_ROW_MARK`], and what a folded
/// group's heading carries for the worst of its members — the heading has no
/// row behind it to offer the slot, so it is the host's answer and only
/// that, which keeps a group's mark the same shape as its members'.
///
/// A running mark breathes: its colour fades towards [`BREATH_FLOOR`] and
/// back over [`BREATH_FRAMES`] frames, so a row whose agent is working can be
/// told from one whose agent stopped without a pointer over it. The other
/// three states stay still — they are each waiting on a person or on nothing,
/// and a mark that moved for them would be asking for a look it has already
/// asked for with its colour and the glyph cut into it.
pub fn status_mark(workspace: &Workspace, status: AgentStatus) -> Box<dyn Element> {
    let color = mark_color(workspace, status);
    match workspace.options().status_marks {
        StatusMarks::Dots => disc(
            color,
            disc_glyph(status, workspace.motion_is_reduced()).map(|icon| (icon, status)),
        ),
        StatusMarks::Glyphs => glyph(status, color),
    }
}

/// The glyph drawn inside the disc for `status`, if it has one.
///
/// WCAG's 1.4.1: a colour cannot be the only thing that tells a row asking
/// for a person from a row whose agent failed. Amber and red are a pair a
/// person with a red-green deficiency cannot separate, and a pair that a
/// theme with a muted palette, a greyscale screenshot or a glance across the
/// room cannot either. So each state that asks for a look carries a shape
/// of its own as well: the `bell` the header's "waiting" chip already uses
/// for the same panes, and the `x` everybody reads as "it failed".
///
/// Running has its own shape already, which is movement — the breath — and
/// it keeps only that while the window is allowed to move. When it is not,
/// a still accent disc is told from an idle one by colour alone again, so a
/// `play` stands in for the breath, the glyph the "Glyphs" marks use for the
/// same state. Idle, which here also means "no agent at all", has nothing:
/// the plain grey disc is the quietest mark, and the absence of a glyph is
/// what quiet looks like.
fn disc_glyph(status: AgentStatus, still: bool) -> Option<Lucide> {
    match status {
        AgentStatus::Idle => None,
        AgentStatus::Running => still.then_some(Lucide::Play),
        AgentStatus::NeedsInput => Some(Lucide::Bell),
        AgentStatus::Failed => Some(Lucide::X),
    }
}

/// How much of the disc the glyph inside it takes.
///
/// The disc is about eighteen pixels across; at this share the glyph is
/// eleven, which leaves a ring of the status colour round it wide enough to
/// read as a filled disc with something in it rather than as a glyph with a
/// coloured halo. Larger, and the bell's flare touches the edge.
const DISC_GLYPH_RATIO: f32 = 0.62;

/// The stroke the glyph inside the disc is drawn with, in Lucide's 24-unit
/// grid.
///
/// Lucide's own 2 scaled to eleven pixels is under a pixel wide, which at
/// 1x is a grey smear on the fill rather than a line. At 3 the stroke is
/// about a pixel and a half, enough for the cross and the bell to be shapes
/// on a standard-density display.
const DISC_GLYPH_STROKE: f32 = 3.;

/// The colour a status's mark is drawn in at this moment: its own, faded by
/// the breath when it is running.
fn mark_color(workspace: &Workspace, status: AgentStatus) -> Color {
    let color = status_color(status);
    if status != AgentStatus::Running {
        return color;
    }
    color.with_alpha((f32::from(color.a) * breath(workspace.breath())).round() as u8)
}

/// The status, small, on the corner of a mark a plugin drew.
///
/// A running agent is the Duo pirate grinning (see [`crate::duo`]): a moving
/// mouth is legible at a size where a fading dot is a smudge. A frame every
/// two breaths, because a list may hold several of him, and a dozen mouths
/// at full speed is a flicker.
///
/// Needing input is a dot in the disc's colour at a badge's inside size,
/// with no ring: a saturated dot over an emoji does not need one. Failing is
/// a cross in its own colour instead, at the pirate's size: the disc's
/// glyphs cut into an eight-pixel dot are a pixel or two of contrast and
/// read as nothing, but the cross drawn as the whole pip is a shape on its
/// own, so the three a plugin's mark can carry — a pirate, a dot and a
/// cross — are three shapes and not two colours of one. The same whatever
/// "Status marks" says, since a glyph inside a glyph at this size is a
/// smudge either way.
fn status_pip(workspace: &Workspace, status: AgentStatus) -> Box<dyn Element> {
    match status {
        AgentStatus::Running => {
            return crate::duo::mark(workspace.breath() / 2, PIP_PIRATE_SIZE);
        }
        AgentStatus::Failed => {
            return Icon::new(Lucide::X, PIP_PIRATE_SIZE)
                .with_color(status_color(status))
                .with_stroke_width(PIP_CROSS_STROKE)
                .finish();
        }
        AgentStatus::Idle | AgentStatus::NeedsInput => {}
    }
    let diameter = MARK_SIZE * BADGE_RATIO - 2. * BADGE_RING;
    ConstrainedBox::new(
        Container::new(Empty::new().finish())
            .with_background_color(status_color(status))
            .with_corner_radius(CornerRadius::with_all(Radius::Percentage(50.)))
            .finish(),
    )
    .with_width(diameter)
    .with_height(diameter)
    .finish()
}

/// How big the pirate on a plugin's mark is drawn.
///
/// Tried at 10, 12 and 14 over the emoji plugin's marks, and 10 is the one
/// that was picked: the grin and the teeth still read, and he stays a mark
/// on the emoji's corner rather than a second emoji beside it.
pub const PIP_PIRATE_SIZE: f32 = 10.;

/// The stroke a failed pip's cross is drawn with, in Lucide's 24-unit grid.
///
/// Heavy, because the cross is all there is of the pip: at ten pixels
/// Lucide's own 2 is a hairline that an emoji's colours swallow, and at 4
/// the two bars are close to the weight of the dot it stands beside.
const PIP_CROSS_STROKE: f32 = 4.;

/// How long one frame of a running mark's breath is held.
///
/// Slow enough that a dozen working rows are a calm list rather than a
/// flicker, and quick enough that the fade reads as a fade and not as steps:
/// at this rate a full breath is twenty-five frames.
pub const BREATH_FRAME: std::time::Duration = std::time::Duration::from_millis(80);

/// How many frames one breath takes, in and out: two seconds at
/// [`BREATH_FRAME`], about a resting breath.
pub const BREATH_FRAMES: usize = 25;

/// The faintest a running mark gets, as a share of its colour's own alpha.
///
/// Not zero: a mark that vanished would leave a row that, for a moment, says
/// nothing at all, which is idle's job and not running's.
const BREATH_FLOOR: f32 = 0.3;

/// How much of its colour a running mark shows `frame` frames into breathing.
///
/// A cosine rather than a triangle, so the mark eases at both ends instead of
/// bouncing off them. Frame zero is the full colour, which is what a still
/// window — a snapshot, a test, an agent that has only just started — draws.
fn breath(frame: usize) -> f32 {
    let phase = (frame % BREATH_FRAMES) as f32 / BREATH_FRAMES as f32;
    let swell = 0.5 + 0.5 * (phase * std::f32::consts::TAU).cos();
    BREATH_FLOOR + (1. - BREATH_FLOOR) * swell
}

/// What a row's mark is when nothing has replaced it: a status-coloured disc.
///
/// Warp draws a glyph inside the circle and a status ring past its
/// bottom-right corner. Crook draws one mark instead of two, in the same
/// reserved box, so rows line up with Warp's: the status is the disc's own
/// colour, and `inside` — the [`disc_glyph`] for the status, with the status
/// it is for — is cut into it in a colour that reads on that fill, so the
/// colour is never the only thing saying it. The corner it left free is what
/// [`TAB_ROW_BADGE`] is. The other answer, for a person who would rather read
/// shapes than discs at all, is [`glyph`].
fn disc(color: Color, inside: Option<(Lucide, AgentStatus)>) -> Box<dyn Element> {
    let diameter = MARK_SIZE * DISC_RATIO;

    let mut fill = Stack::new().with_child(
        ConstrainedBox::new(
            Container::new(Empty::new().finish())
                .with_background_color(color)
                .with_corner_radius(CornerRadius::with_all(Radius::Percentage(50.)))
                .finish(),
        )
        .with_width(diameter)
        .with_height(diameter)
        .finish(),
    );
    if let Some((icon, status)) = inside {
        // Measured against the status's own colour rather than `color`,
        // which is the same but for the breath's alpha: a glyph is only ever
        // drawn on a disc that holds still.
        fill.add_child(
            Align::new(
                Icon::new(icon, diameter * DISC_GLYPH_RATIO)
                    .with_color(theme().mark_on(status_color(status)))
                    .with_stroke_width(DISC_GLYPH_STROKE)
                    .finish(),
            )
            .finish(),
        );
    }

    ConstrainedBox::new(fill.finish())
        .with_width(diameter)
        .with_height(diameter)
        .finish()
}

/// The same mark as a shape rather than a fill: what the host draws under
/// [`StatusMarks::Glyphs`].
///
/// A Lucide glyph per state in the status colour, in the disc's own box, so
/// a row is exactly as wide and as tall with either. The states are the
/// four words `crook --agent` takes, and each glyph is one the window already
/// uses for that state where it can be: `play` is what a running thing has
/// always been drawn as, and the `bell` is the header's chip for the panes
/// that are waiting. The `circle` is hollow so that idle is the quietest of
/// the four — the disc's grey was already the one that said nothing — and
/// the cross in a ring is the failure everybody recognises. Nothing here
/// turns: the `play` breathes like the disc does, in `color`, and that is
/// the one movement either mark makes.
fn glyph(status: AgentStatus, color: Color) -> Box<dyn Element> {
    let icon = match status {
        AgentStatus::Idle => Lucide::Circle,
        AgentStatus::Running => Lucide::Play,
        AgentStatus::NeedsInput => Lucide::Bell,
        AgentStatus::Failed => Lucide::CircleX,
    };

    Icon::new(icon, MARK_SIZE * DISC_RATIO)
        .with_color(color)
        .finish()
}

/// tmux's `Z`, on the row of the pane that has its tab to itself.
///
/// The row is the one place a hidden split is visible at all — the body is
/// showing one pane and nothing about it says there are others — so the mark
/// goes on the pane that is doing the hiding, which is the only row a person
/// is looking at.
fn zoom_badge(workspace: &Workspace, row: &TabRow<'_>) -> Option<Box<dyn Element>> {
    let group = workspace.tabs().get(row.tab)?.panes();
    if !group.is_zoomed() || !group.is_focused(row.pane) {
        return None;
    }
    Some(
        Text::new("Z", workspace.fonts().ui, ZOOM_LETTER_SIZE)
            .with_color(theme().text_primary)
            .with_style(Properties {
                weight: Weight::Semibold,
                ..Properties::default()
            })
            .finish(),
    )
}

/// A badge, in its own disc of the row's ground.
///
/// The size is the host's and not the plugin's, for the reason no measurement
/// in this tier is a plugin's: a badge that could name its own size is a badge
/// that is the wrong size on a display it was not written for, and this one
/// has 11 pixels to be right in.
fn ringed(badge: Box<dyn Element>) -> Box<dyn Element> {
    let inside = MARK_SIZE * BADGE_RATIO - 2. * BADGE_RING;

    Container::new(
        ConstrainedBox::new(Align::new(badge).finish())
            .with_width(inside)
            .with_height(inside)
            .finish(),
    )
    .with_background_color(theme().surface)
    .with_corner_radius(CornerRadius::with_all(Radius::Percentage(50.)))
    .with_uniform_padding(BADGE_RING)
    .finish()
}
