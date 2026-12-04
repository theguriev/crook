//! What Crook was showing when it was last closed, and the file it is
//! remembered in.
//!
//! # Why these types exist at all
//!
//! Nothing here is a live type. [`Tab`] holds a
//! [`PaneGroup`] holding [`Pane`]s
//! holding [`AgentSession`](crate::tab::AgentSession)s, and every one of them
//! carries identity — a [`PaneId`] minted from a
//! process-wide counter — that means nothing in a later process. Beside them,
//! in the workspace rather than in the model, sit mouse states, drag gestures,
//! scroll offsets and terminal handles, none of which is a fact about what was
//! open.
//!
//! So a snapshot is a separate shape, and it is deliberately thin: a title, a
//! directory, a share of a split, an agent's name. Serialising the live types
//! would mean deriving `Serialize` on everything they reach and then
//! remembering, every time one of them grew a field, whether that field was a
//! fact about the work or a fact about a pointer. Warp draws the line in the
//! same place and for the same reason.
//!
//! # What is not remembered, and why
//!
//! **Not the scrollback, and not what any command printed.** A terminal
//! session is a process; the process is gone. What comes back is a shell in
//! the directory the old one was in, which is the useful half and the only
//! honest one — a window that redrew yesterday's output over a shell that had
//! never run any of it would be lying about the state of the machine.
//!
//! **Not the process, and not its command line — but the agent's name.** A
//! pane that was running a coding agent remembers which one, as the program
//! name in [`crate::agent`]'s table and nothing after it: the rest of the
//! line is where a prompt is typed, and this is a file anybody with the home
//! directory can read. The conversation outlives the process, on disk and
//! keyed by the directory it was had in, so the name is enough for the
//! restored pane to offer the agent's resume line — typed into its composer,
//! unsent, because starting a process is a person's press and not a
//! restore's. See [`resume_offers`] for which line each pane is offered.
//! Beside the name, for an agent that was not started by it, the package
//! runner or version manager it was started through — `npx
//! @google/gemini-cli` — since without it the line is a program the person
//! does not have; never the assignments or options around it — see
//! [`PaneSnapshot::launcher`].
//!
//! **Not the settings pane.** It is a pane, so it *could* be, and it should not
//! be: it is a thing somebody opened to change a setting, and a window that
//! came back with it still open would be answering a question nobody asked
//! twice.
//!
//! # Nothing here can cost a person their window
//!
//! Exactly the rule [`crate::settings`] follows. Every failure — no
//! configuration directory, no file, a file that cannot be read, JSON that is
//! not the shape this build expects — is one line in the log and a fresh
//! window with one tab in it. A session file is a convenience, and a
//! convenience that could refuse to start would be a bug.
//!
//! What a bad file *does* cost is kept: a file that did not read whole is
//! copied, byte for byte, into `session-backups/` beside it before anything
//! can overwrite it — see [`back_up_unreadable`] — so that the tab a build
//! dropped is still there to be read by a person.
//!
//! # One window keeps the file
//!
//! There is one file and Crook can have several windows, each its own
//! process. When every ordinary window read the file and wrote it, a second
//! one opened with a copy of the first one's tabs, each offering to resume
//! an agent already running in the first, and from then on each window's
//! changes overwrote the other's. The next launch got back whichever window
//! saved last, and the other window's tabs were gone without a word. So the
//! first ordinary window [`claim`]s the file, and only that window reads it
//! and writes it. A later one opens fresh and leaves the file alone. One file
//! per window, all of them restored at the next launch, would be the fuller
//! answer, and is a much larger change than this one.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::agent::{Launch, Resume};
use crate::settings::{atomic_write, ensure_directory};
use crate::tab::{
    DEFAULT_FLEX, Layout, Node, Pane, PaneGroup, PaneId, SplitAxis, Tab, TabGroup, TabId, TabStrip,
};

/// The file the last session is remembered in.
const SESSION_FILE: &str = "session.json";
/// The directory beside it that keeps copies of session files this build
/// could not read whole — see [`back_up_unreadable`].
const BACKUP_DIRECTORY: &str = "session-backups";
/// The file beside the session file whose lock says which window keeps it.
///
/// A file of its own rather than a lock on the session file, for two
/// reasons. A save replaces the session file by renaming a new one over it —
/// see [`atomic_write`] — and a lock belongs to the file it was taken on, so
/// the first save would leave the lock on a file nobody opens any more.
/// And on Windows a lock is mandatory: one on the session file would refuse
/// the keeper's own saves.
///
/// Never removed. Deleting it while the next window opens it would let two
/// windows hold locks on two different files of the same name. An empty
/// file left beside the session is a smaller cost than that.
const LOCK_FILE: &str = "session.lock";
/// How many of those copies are kept. Three is enough to see what a run of
/// bad launches left behind and few enough that the directory never grows
/// into a thing that needs its own tidying.
const BACKUPS_KEPT: usize = 3;

/// The most tabs and panes a session file is allowed to restore.
///
/// A file this build did not write — hand-edited, or truncated by a full disk
/// and then repaired by something else — must not be able to make Crook open
/// ten thousand ptys before drawing its first frame. It is a bound rather than
/// a validation because there is no correct number: any file naming more than
/// this is one nobody meant.
const MAX_TABS: usize = 64;
/// See [`MAX_TABS`].
const MAX_PANES: usize = 16;

/// The window as it was, and every tab in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    /// The tabs, in bar order.
    pub tabs: Vec<TabSnapshot>,
    /// Which of them was active, as a position in `tabs`.
    ///
    /// A position rather than an id, because an id is a fact about the process
    /// that wrote it. Out of range is clamped rather than refused: it names
    /// the tab that would have been selected, and the first tab is a better
    /// answer than no window.
    pub active: usize,
    /// How big the window was, in logical pixels — when it was maximised or
    /// fullscreen, how big it was before, which is the size it goes back to.
    ///
    /// `None` for a session written before there was a window to measure —
    /// which is what a `--snapshot` run leaves — and for a file that predates
    /// this key. A file written before the window's state was kept beside it
    /// may hold a maximised window's size here, which opens as an ordinary
    /// window that size, as it always did.
    pub window: Option<[f32; 2]>,
    /// Where the window's top-left corner was, in the desktop's own
    /// coordinates — see [`Placement::position`].
    ///
    /// `None` where the desktop does not say, which is Wayland, and for a
    /// file that predates this key; the desktop places that window.
    pub window_position: Option<[i32; 2]>,
    /// Whether the window filled the work area.
    pub maximized: bool,
    /// Whether the window had the whole screen.
    pub fullscreen: bool,
    /// The groups those tabs were folded under, in the order they first
    /// appeared in the list.
    ///
    /// Membership is written on the tab, as a position in here, for the same
    /// reason it lives on the live [`Tab`]: the tabs are already an ordered
    /// list, and a second list of the same tabs written into the same file is
    /// a second answer nothing stops from disagreeing with the first — and
    /// this one is a file a person can edit.
    pub groups: Vec<GroupSnapshot>,
}

/// Where the window is on the desktop and what it is doing, as the session
/// file keeps it.
///
/// The window's facts beside the tabs, told by the windowing layer each time
/// they change — see `Workspace::window_placed` — and written with the tabs.
/// A type of its own, here, rather than the windowing layer's, because nothing
/// in the workspace names that layer: a test and the headless snapshot have
/// no window to be told about.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placement {
    /// The window's inner size in logical pixels when it is neither maximised
    /// nor fullscreen.
    pub size: [f32; 2],
    /// Where its top-left corner is when it is neither, in the desktop's own
    /// coordinates: pixels on Windows and X11, points on macOS. `None` where
    /// the desktop does not say, which is Wayland.
    pub position: Option<[i32; 2]>,
    /// Whether it fills the work area.
    pub maximized: bool,
    /// Whether it has the whole screen.
    pub fullscreen: bool,
}

impl Placement {
    /// A window known only by the size of its frame: one that was never told
    /// where it is, because nothing is behind it.
    pub fn sized(size: [f32; 2]) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }
}

/// One group: what its heading said, and whether it was folded away.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupSnapshot {
    /// What the heading said.
    pub name: String,
    /// Whether its members were folded away behind it.
    pub collapsed: bool,
}

/// One tab: what it was called, and the panes it held.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSnapshot {
    /// The name the tab was created with. Not its derived title: that came
    /// from a shell that no longer exists.
    pub name: String,
    /// Whether the panes were divided left-to-right rather than top-to-bottom.
    ///
    /// The whole of the split's shape in a file written before a split could
    /// nest, and still written beside [`Self::layout`] as the way the
    /// outermost split went: a build from before then reads a nested split as
    /// the row or column it can draw, with every pane in it, rather than
    /// dropping the tab.
    pub horizontal: bool,
    /// How the split nests, as its cells in pre-order — see [`LayoutCell`] —
    /// naming each pane by its position in `panes`.
    ///
    /// `None` for a tab of one pane and for a file written before a split
    /// could nest, which restores as one row or column of `panes` the way
    /// `horizontal` says, exactly as it always did. A value this build cannot
    /// read is `None` too, rather than the tab: the panes still come back, in
    /// a row.
    #[serde(
        deserialize_with = "a_layout_or_none",
        skip_serializing_if = "Option::is_none"
    )]
    pub layout: Option<Vec<LayoutCell>>,
    /// Which pane had the keyboard, as a position in `panes`.
    pub focused: usize,
    /// Whether that pane had the whole tab to itself, with the split kept
    /// underneath.
    ///
    /// Remembered for the reason a pane's share is: it is a fact about how
    /// the work was laid out, and a window that came back with the split it
    /// had a moment ago hidden again is the window that was closed.
    pub zoomed: bool,
    /// The panes, in render order.
    pub panes: Vec<PaneSnapshot>,
    /// Whether it was held at the front of its block.
    ///
    /// The order in `tabs` already carries where it *was*; this is what makes
    /// it stay there, and what draws the pin on its row.
    pub pinned: bool,
    /// The colour a person put on it, by name.
    ///
    /// A name rather than a number, because the numbers are an enum's
    /// discriminants and those are ours to reorder; a name a person's file
    /// carries is not. One nothing matches reads as no colour — see
    /// [`TabColor::named`](crate::tab::TabColor::named).
    pub color: Option<String>,
    /// The emoji a person chose for it, as the grapheme itself.
    ///
    /// One that is not a single short grapheme — a hand-edited file — reads
    /// as none, the way an unknown colour does.
    pub emoji: Option<String>,
    /// The group this tab was in, as a position in
    /// [`Session::groups`](Session::groups).
    ///
    /// `None` for an ungrouped tab and for a file that predates this key. A
    /// position out of range is read as `None` rather than refused: a tab in
    /// no group is a better answer than no window.
    pub group: Option<usize>,
    /// How recently it was used: `0` for the tab that was active, `1` for the
    /// one used before it, and so on.
    ///
    /// Closing the active tab and going back to the tab used before it both
    /// go by this order, and a window that came back without it sent both to
    /// a tab nobody had come from — restoring adds the tabs in bar order, and
    /// left the order of use the reverse of the bar. On the tab rather than as
    /// a list of positions for the reason `group` is. `None` for a file that
    /// predates this key and for a closed tab's snapshot, since a place in a
    /// whole window's order is [`Session::of`]'s to fill in. Two tabs with one
    /// number keep their bar order between them, and a tab with none goes
    /// after every tab with one.
    pub recency: Option<usize>,
    /// Where it was in the order a person arranged the tabs in, while the
    /// list is sorted by activity instead: `0` for the tab that was first.
    ///
    /// The tabs are written in the order they are in, and sorted that is the
    /// sort's; this is what lets switching the sort off after a restart give
    /// back the arrangement from before it — see
    /// [`TabStrip::sort_by_activity`]. On the tab for the reason `recency`
    /// is. `None` in a window whose list is not sorted, for a tab opened
    /// since it was, for a closed tab's snapshot, and for a file that
    /// predates this key.
    pub arranged: Option<usize>,
}

/// One cell of a split as the session file keeps it: a pane, or a branch
/// whose cells are the ones after it.
///
/// A tab's [`TabSnapshot::layout`] is its cells in pre-order — each branch,
/// then each of its `children` cells in turn, with theirs — rather than JSON
/// nested as deep as the split is. Nested, a branch was three levels of the
/// file, and forty-odd splits alternating down and right in one tab took it
/// past the parser's depth limit: the whole file then failed to read, every
/// tab in it. Flat, the file is as deep as one cell however the split nests.
///
/// Its own shape rather than [`Layout`]'s, because that one names panes by an
/// identity that means nothing in a later process; this names them by their
/// place in [`TabSnapshot::panes`], which is in render order, so a leaf's
/// share is the pane's own `flex` and only a branch carries one here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutCell {
    /// The pane at this position in `panes`.
    Pane(usize),
    /// A branch, whose cells are the next `children` in the list.
    Split(SplitCell),
}

/// A branch of a split, as the session file keeps it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SplitCell {
    /// Whether its cells are side by side rather than stacked.
    pub horizontal: bool,
    /// Its share of the branch it is in, from a dragged divider.
    pub flex: f32,
    /// How many cells it divides, which are the ones after it.
    pub children: usize,
}

/// The most cells of a layout a restore reads.
///
/// Four for every pane a tab may restore, which is more than any split of
/// them has — a tree in shape has fewer cells than twice its panes — and is
/// what bounds the recursion that rebuilds it: a file nobody wrote can nest
/// a branch in a branch for as long as it likes.
const MAX_LAYOUT_CELLS: usize = 4 * MAX_PANES;

/// One pane: where its shell was, and how much of the split it took.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneSnapshot {
    /// The name the session was created with.
    pub title: String,
    /// What a person renamed it to, if they did.
    ///
    /// Kept and the agent's own derived title is not, which is the same
    /// judgement [`AgentSession::display_title`](crate::tab::AgentSession)
    /// makes every frame: a name somebody typed is a fact about what they are
    /// doing, and a name an agent chose belongs to a process that is not
    /// running any more.
    pub custom_title: Option<String>,
    /// Where the shell was working, as the shell last reported it.
    ///
    /// This is the whole point of the file: a window that comes back with its
    /// shells in the directories they were in is a window somebody can carry
    /// on working in. On the machine [`Self::remote_host`] names, when it
    /// names one.
    pub working_directory: Option<PathBuf>,
    /// The machine that directory is on, when it is not this one — a shell on
    /// the far side of an `ssh` — by the name the shell gave it.
    ///
    /// What keeps a restore from starting a shell *here* in the far side's
    /// directory, which on a machine laid out the same way is this machine's
    /// checkout of something, and from offering an agent's resume line there:
    /// the conversation is on the other machine too. A pane that had one
    /// comes back as a new shell in the directory a new tab opens in. `None`
    /// for a pane on this machine, and for a file that predates this key.
    pub remote_host: Option<String>,
    /// The share of the split this pane took, from a dragged divider.
    pub flex: f32,
    /// The coding agent the pane was running, by its program's name —
    /// `claude`, `codex` — and nothing else of its command line but
    /// [`Self::launcher`].
    ///
    /// The one fact about a process the file keeps, and it is a name rather
    /// than the process: see the module docs. A value that is not a string —
    /// a hand edit, another build — reads as no agent rather than costing the
    /// tab, since a pane that comes back without its resume line has lost
    /// much less than one that does not come back.
    #[serde(deserialize_with = "a_name_or_none")]
    pub agent: Option<String>,
    /// What that agent was started through, when it was not its own name:
    /// a package runner and the agent's package, or a version manager —
    /// `npx @google/gemini-cli`, `mise x node@22 -- claude`.
    ///
    /// Kept because a resume line is run the same way or not at all:
    /// somebody who follows Gemini CLI's quick start runs it through `npx`
    /// and has no `gemini` on `PATH`. Rebuilt by
    /// [`launch_of`](crate::agent::launch_of) rather than copied from the
    /// line, so never an assignment or a runner's option, which is where an
    /// API key or a registry's password would be. `None` for an agent
    /// started by its name and for a file that predates this key; a value
    /// that is not a string reads as `None`, as [`Self::agent`]'s does, and
    /// one that is not a launcher at all comes back as the agent alone.
    #[serde(deserialize_with = "a_name_or_none")]
    pub launcher: Option<String>,
    /// When something last happened here, in seconds since the Unix epoch:
    /// see [`AgentSession::last_activity`](crate::tab::AgentSession).
    ///
    /// What a list sorted by activity is ordered by, kept so that a window
    /// that comes back sorts its tabs as they were and each row still says
    /// when. As of the last save, which news alone does not cause unless it
    /// moved a tab: a time a little stale after a crash costs less than a
    /// write of the file for every command. `None` for a pane nothing has
    /// happened in, and for a file that predates this key; a value that is
    /// not a number reads as `None`, as [`Self::agent`]'s does.
    #[serde(deserialize_with = "seconds_or_none")]
    pub last_activity: Option<u64>,
    /// Whether a person muted it: see
    /// [`AgentSession::muted`](crate::tab::AgentSession). Left out of the
    /// file for a pane that is not, and `false` for a file that predates
    /// this key; a value that is not a boolean reads as `false`, as
    /// [`Self::agent`]'s reads as none.
    #[serde(
        deserialize_with = "true_or_false",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub muted: bool,
}

impl Session {
    /// Whether there is anything worth restoring.
    ///
    /// A session with no tabs is one written by something that had none, and
    /// restoring it would be opening a window with no panes — which the strip
    /// refuses to represent anyway.
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.tabs.iter().all(|tab| tab.panes.is_empty())
    }

    /// The window size to open at, when the file named one that makes sense.
    ///
    /// A size of zero, a negative one or a `NaN` is a file this build did not
    /// write; the caller's own default is a better answer than a window
    /// nobody can see.
    pub fn window_size(&self) -> Option<[f32; 2]> {
        let size = self.window?;
        (size[0].is_finite() && size[0] >= 1. && size[1].is_finite() && size[1] >= 1.)
            .then_some(size)
    }

    /// Records what a strip is showing, in a window placed as `window` says.
    ///
    /// The settings pane is left out, and with it any tab that held nothing
    /// else — see the module docs.
    pub fn of(strip: &TabStrip, window: Option<Placement>) -> Self {
        let mut tabs = Vec::with_capacity(strip.len());
        let mut active = 0;
        // In first-appearance order, which for a contiguous run is list order.
        // The tabs below name one by its position here.
        let groups: Vec<crate::tab::GroupId> = strip.groups().map(TabGroup::id).collect();
        let group_snapshots: Vec<GroupSnapshot> = strip
            .groups()
            .map(|group| GroupSnapshot {
                name: group.name().to_owned(),
                collapsed: group.is_collapsed(),
            })
            .collect();

        let mut written = Vec::with_capacity(strip.len());
        for tab in strip.iter() {
            let Some(mut snapshot) = TabSnapshot::of(tab) else {
                continue;
            };
            if strip.is_active(tab.id()) {
                active = tabs.len();
            }
            snapshot.group = tab
                .group()
                .and_then(|id| groups.iter().position(|held| *held == id));
            tabs.push(snapshot);
            written.push(tab.id());
        }

        // Counted among the tabs written, so a tab left out — the settings
        // pane's — leaves no gap in the numbers.
        let used: Vec<TabId> = strip
            .mru()
            .iter()
            .copied()
            .filter(|id| written.contains(id))
            .collect();
        for (snapshot, id) in tabs.iter_mut().zip(&written) {
            snapshot.recency = used.iter().position(|used| used == id);
            snapshot.arranged = strip.arranged_place(*id);
        }

        Self {
            tabs,
            active,
            window: window.map(|window| window.size),
            window_position: window.and_then(|window| window.position),
            maximized: window.is_some_and(|window| window.maximized),
            fullscreen: window.is_some_and(|window| window.fullscreen),
            groups: group_snapshots,
        }
    }

    /// Builds the strip this session describes, or `None` when it describes
    /// nothing.
    ///
    /// Every id in the result is minted fresh. Nothing about a previous
    /// process's identities is carried across, which is what makes a restored
    /// window indistinguishable from one somebody opened by hand.
    pub fn restore(&self) -> Option<TabStrip> {
        let mut strip = TabStrip::empty();
        let mut opened: usize = 0;
        // Which tabs each group named, gathered as they come back so that a
        // group can be made once out of the tabs that actually restored.
        let mut members: Vec<Vec<TabId>> = vec![Vec::new(); self.groups.len()];
        // The tab the file had selected, or the first after it to come back
        // when it did not: a tab dropped ahead of it no longer shifts the
        // selection onto its neighbour.
        let mut active = None;
        let mut last = None;
        // The tabs that came back with a place in the order of use, and that
        // place.
        let mut used: Vec<(usize, TabId)> = Vec::new();
        // And those that came back with a place in a person's arrangement.
        let mut arranged: Vec<(usize, TabId)> = Vec::new();

        // Every directory asked about at once, off this thread and against
        // one deadline, before any pane is built: see [`Present`].
        let present = Present::check(
            self.tabs
                .iter()
                .take(MAX_TABS)
                .flat_map(|tab| tab.panes.iter().take(MAX_PANES))
                .filter_map(PaneSnapshot::local_directory),
        );
        for (position, snapshot) in self.tabs.iter().take(MAX_TABS).enumerate() {
            let Some(tab) = snapshot.restore_with(&present) else {
                continue;
            };
            let id = tab.id();
            strip.adopt(tab);
            opened += 1;
            if position >= self.active && active.is_none() {
                active = Some(id);
            }
            last = Some(id);
            if let Some(recency) = snapshot.recency {
                used.push((recency, id));
            }
            if let Some(place) = snapshot.arranged {
                arranged.push((place, id));
            }

            if let Some(group) = snapshot.group
                && let Some(members) = members.get_mut(group)
            {
                members.push(id);
            }
        }
        if opened == 0 {
            return None;
        }

        // After every tab, because a group is made out of tabs that are
        // already in the strip — and in file order, so the groups come back in
        // the order the panel drew them.
        for (group, members) in self.groups.iter().zip(members) {
            strip.adopt_group(group.name.clone(), group.collapsed, &members);
        }

        // Stable, so two tabs a hand edit gave one number keep their bar
        // order between them.
        used.sort_by_key(|(recency, _)| *recency);
        let used: Vec<TabId> = used.into_iter().map(|(_, id)| id).collect();

        // Clamped rather than refused: an index past the end names the tab
        // that would have been selected, and the last one is a better answer
        // than no window.
        if let Some(active) = active.or(last) {
            strip.finish_restore(active, &used);
        }
        // Only a file written with the list sorted names any, and a strip
        // told of none is one whose order is still a person's.
        if !arranged.is_empty() {
            arranged.sort_by_key(|(place, _)| *place);
            strip.adopt_arrangement(arranged.into_iter().map(|(_, id)| id).collect());
        }
        Some(strip)
    }

    /// Reads the session file, defaulting past anything unusable.
    pub fn load(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref();
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            // The ordinary case on a first run, so not worth a line.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                log::warn!("could not read {}: {error}", path.display());
                return Self::default();
            }
        };

        // A byte that is not UTF-8 — a crash mid-write, a disk that lost a
        // sector — used to fail the read itself, which took the first-run
        // path above: no line, no copy, and the next save wrote an empty
        // window over every tab. Kept first, then read with the bad bytes
        // replaced, so the tabs they are not in still come back.
        let (text, backed_up) = match String::from_utf8(bytes) {
            Ok(text) => (text, false),
            Err(error) => {
                log::warn!("{} is not UTF-8: {}", path.display(), error.utf8_error());
                back_up_unreadable(error.as_bytes(), path);
                (String::from_utf8_lossy(error.as_bytes()).into_owned(), true)
            }
        };

        match serde_json::from_str(&text) {
            Ok(session) => session,
            Err(error) => {
                // Before the salvage, not after: the first save that follows
                // writes a file that parses over the only evidence of what
                // was dropped.
                if !backed_up {
                    back_up_unreadable(text.as_bytes(), path);
                }
                Self::salvage(&text, path, &error)
            }
        }
    }

    /// What can be kept of a file that did not read whole.
    ///
    /// A file this build cannot read entire is not usually a file it cannot
    /// read at all: one tab written by a build with a key this one spells
    /// differently, one pane with a value that is not the type it should be.
    /// Refusing the file for that opened a fresh window with nothing in it,
    /// which is the one outcome the file exists to prevent. So the tabs are
    /// read one at a time and the one that does not read is the one that is
    /// dropped, with a line that says which; the other keys are read the
    /// same way, each falling back on its own. The file as it was is kept
    /// beside it first, by [`back_up_unreadable`], since the next save
    /// replaces it.
    fn salvage(text: &str, path: &Path, error: &serde_json::Error) -> Self {
        let Ok(serde_json::Value::Object(document)) = serde_json::from_str(text) else {
            log::warn!("could not read {}: {error}", path.display());
            return Self::default();
        };

        let mut session = Self::default();
        // A position in the file's tab list, so it is read before the tabs are
        // and counted down as tabs before it are dropped (below) rather than
        // kept whole: a tab dropped ahead of the active one shifts every tab
        // after it — the active one with them — one place down.
        let active: usize = read_or_default(&document, "active", path);
        if let Some(tabs) = document.get("tabs").and_then(serde_json::Value::as_array) {
            for (position, tab) in tabs.iter().enumerate() {
                match serde_json::from_value::<TabSnapshot>(tab.clone()) {
                    Ok(tab) => {
                        // Every kept tab ahead of the active position is one
                        // the active index has to step over, so that dropping
                        // tab 0 does not come back with tab 2 selected where
                        // the file meant tab 1.
                        if position < active {
                            session.active += 1;
                        }
                        session.tabs.push(tab);
                    }
                    Err(error) => log::warn!(
                        "{} holds a tab at {position} this build cannot read ({error}); \
                         opening without it",
                        path.display()
                    ),
                }
            }
        }
        session.window = read_or_default(&document, "window", path);
        session.window_position = read_or_default(&document, "window_position", path);
        session.maximized = read_or_default(&document, "maximized", path);
        session.fullscreen = read_or_default(&document, "fullscreen", path);
        session.groups = read_or_default(&document, "groups", path);
        session
    }

    /// Writes the session to `path`, atomically.
    ///
    /// Blocking, and belongs on the background pool for the reason
    /// [`Settings::save_blocking`](crate::settings::Settings::save_blocking)
    /// does: it creates a directory, writes a file and renames it.
    pub fn save_blocking(&self, path: &Path) -> Result<()> {
        let mut json =
            serde_json::to_string_pretty(self).context("could not serialize the session")?;
        json.push('\n');

        if let Some(directory) = path.parent() {
            ensure_directory(directory)?;
        }
        atomic_write(path, json.as_bytes())
    }
}

impl TabSnapshot {
    /// Records one tab, with no group and no recency — a group is a position
    /// in a whole session's list and a recency a place in a whole window's
    /// order of use, which [`Session::of`] fills in — or `None` when it holds
    /// nothing worth recording.
    pub(crate) fn of(tab: &Tab) -> Option<Self> {
        let panes: Vec<_> = tab.panes().iter().map(PaneSnapshot::of).collect();
        if panes.is_empty() {
            return None;
        }
        let focused = tab
            .panes()
            .iter()
            .position(|pane| tab.panes().is_focused(pane.id()))
            .unwrap_or(0);
        let root = tab.panes().root();
        let horizontal = match root {
            Node::Leaf(_) => true,
            Node::Branch(branch) => branch.axis() == SplitAxis::Horizontal,
        };
        let layout = match root {
            Node::Leaf(_) => None,
            Node::Branch(_) => {
                let mut cells = Vec::new();
                LayoutCell::record(root, &mut cells, &mut 0);
                Some(cells)
            }
        };
        Some(Self {
            name: tab.name().to_owned(),
            horizontal,
            layout,
            focused,
            zoomed: tab.panes().is_zoomed(),
            panes,
            pinned: tab.is_pinned(),
            color: tab.color().map(|color| color.name().to_owned()),
            emoji: tab.emoji().map(|emoji| emoji.as_str().to_owned()),
            group: None,
            recency: None,
            arranged: None,
        })
    }

    /// Builds the tab this describes, or `None` when it has no panes.
    pub(crate) fn restore(&self) -> Option<Tab> {
        let present = Present::check(
            self.panes
                .iter()
                .take(MAX_PANES)
                .filter_map(PaneSnapshot::local_directory),
        );
        self.restore_with(&present)
    }

    /// The same, with which of its directories are there already known.
    fn restore_with(&self, present: &Present) -> Option<Tab> {
        let first = self.panes.first()?;

        // Born as the session's own name and *then* renamed, rather than born
        // as the name it was carrying: a tab that comes back renamed must
        // still have somewhere to go when the rename is taken back, and the
        // name it was opened with is the only thing that is.
        let born_as = if first.title.is_empty() {
            self.name.clone()
        } else {
            first.title.clone()
        };
        let mut tab = Tab::new(born_as.clone());
        if !self.name.is_empty() {
            tab.set_name(Some(self.name.clone()));
        }
        tab.restore_marks(
            self.pinned,
            self.color.as_deref().and_then(crate::tab::TabColor::named),
            self.emoji.as_deref().and_then(crate::tab::TabEmoji::new),
        );
        // Every pane made up front and put into the shape afterwards, rather
        // than split off one at a time: a split goes beside the focused pane,
        // and a nested shape is not one a run of splits from one end makes.
        let mut panes: Vec<Pane> = Vec::new();
        for (position, pane) in self.panes.iter().take(MAX_PANES).enumerate() {
            panes.push(if position == 0 {
                // Named as the tab was born, which is the name an empty title
                // falls back on.
                let mut made = Pane::new(born_as.clone());
                pane.apply(&mut made, present);
                made
            } else {
                let mut made = Pane::new(pane.title.clone());
                pane.apply(&mut made, present);
                made
            });
        }
        let ids: Vec<PaneId> = panes.iter().map(Pane::id).collect();
        let layout = match &self.layout {
            Some(cells) => LayoutCell::to_layout(cells, &ids),
            // A file from before a split could nest: one row or one column of
            // every pane, which is what it always restored to.
            None => Some(Layout::Split {
                axis: if self.horizontal {
                    SplitAxis::Horizontal
                } else {
                    SplitAxis::Vertical
                },
                flex: DEFAULT_FLEX,
                children: ids.iter().copied().map(Layout::Pane).collect(),
            }),
        };
        let layout = layout.unwrap_or_else(|| Layout::Split {
            axis: SplitAxis::Horizontal,
            flex: DEFAULT_FLEX,
            children: Vec::new(),
        });
        *tab.panes_mut() = PaneGroup::from_layout(panes, &layout)?;

        // By the file's list, which `focused` is a position in, rather than
        // by the order the layout draws them in: a hand-edited layout may
        // draw them in another.
        if let Some(id) = ids.get(self.focused.min(ids.len().saturating_sub(1))) {
            tab.panes_mut().focus(*id);
        }
        // After the focus, since moving it is one of the things that ends a
        // zoom.
        tab.panes_mut().set_zoomed(self.zoomed);
        Some(tab)
    }
}

impl PaneSnapshot {
    /// Records one pane.
    pub(crate) fn of(pane: &Pane) -> Self {
        let session = pane.session();
        let launch = session.launch();
        Self {
            title: session.title.clone(),
            custom_title: session.custom_title.clone(),
            working_directory: session.shown_directory().map(Path::to_path_buf),
            remote_host: session.remote.as_ref().map(|remote| remote.host.clone()),
            flex: pane.flex(),
            agent: launch.as_ref().map(|launch| launch.agent.to_owned()),
            launcher: launch.and_then(|launch| launch.launcher),
            last_activity: session
                .last_activity
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .map(|since| since.as_secs()),
            muted: session.muted,
        }
    }

    /// Builds the pane this describes on its own, for a tab still open to
    /// take it back: a pane closed out of a split and reopened.
    pub(crate) fn restore(&self) -> Pane {
        let mut pane = Pane::new(self.title.clone());
        let present = Present::check(self.local_directory());
        self.apply(&mut pane, &present);
        pane
    }

    /// The directory a shell would be started in on this machine, if the
    /// pane was in one here: not one on another machine, whatever this one
    /// has at the same path.
    fn local_directory(&self) -> Option<&Path> {
        self.working_directory
            .as_deref()
            .filter(|_| self.remote_host.is_none())
    }

    fn apply(&self, pane: &mut Pane, present: &Present) {
        pane.set_flex(self.flex);
        pane.session_mut().custom_title = self.custom_title.clone();
        pane.session_mut().muted = self.muted;
        // Whatever became of the directory: when it happened is a fact about
        // the row, not about where its shell starts.
        pane.session_mut().last_activity = self
            .last_activity
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
        // Only a directory that still exists. A repository moved or deleted
        // between two launches would otherwise start a shell in a directory
        // that is not there, which most shells answer by starting in `/` — a
        // worse answer than the one Crook was started from. And only one on
        // this machine: another machine's is not where the new shell is,
        // whatever this one has at the same path.
        if self
            .local_directory()
            .is_some_and(|path| present.holds(path))
        {
            pane.session_mut().working_directory = self.working_directory.clone();
            // Only here, beside the directory: the conversation is kept by
            // the directory it was had in, and offered anywhere else it would
            // resume another directory's work, or none. By the table's name
            // for it, so a hand-edited name that no agent answers to comes
            // back as nothing, and a launcher only in a shape the table's
            // reading of a command line gives back.
            pane.session_mut().restored_agent = self
                .agent
                .as_deref()
                .and_then(|agent| Launch::remembered(agent, self.launcher.as_deref()));
        }
    }
}

/// Which of a session's directories are there, asked off the thread that
/// draws.
///
/// A directory is asked about with a `stat`, and a `stat` of a path on a
/// network mount that has gone away — sshfs after the laptop changed
/// networks, a hard NFS mount whose server is down — blocks in the kernel
/// until the mount times out, and on hard NFS never does. Asked on the thread
/// that draws, before the first frame, that was a window that never opened,
/// with nothing on screen to say why and no way out but deleting the session
/// file. So each is asked on a thread of its own, all of them at once, and
/// whatever has not answered by [`Present::DEADLINE`] is taken for gone: its
/// pane comes back where a new one starts, the way a deleted directory's
/// does. A thread still stuck in the kernel is left there; it holds nothing
/// and ends when the mount does.
#[derive(Debug, Default)]
struct Present(std::collections::HashSet<PathBuf>);

impl Present {
    /// How long a restore waits for its directories, all of them together.
    /// A local disk answers in microseconds, a live network mount in
    /// milliseconds; a dead one in tens of seconds or never.
    const DEADLINE: std::time::Duration = std::time::Duration::from_millis(500);

    /// Asks whether each of `directories` is one, within [`Self::DEADLINE`].
    fn check<'a>(directories: impl IntoIterator<Item = &'a Path>) -> Self {
        Self::check_with(directories, Self::DEADLINE, |path| path.is_dir())
    }

    /// The same, with the deadline and the question given: a test's.
    fn check_with<'a>(
        directories: impl IntoIterator<Item = &'a Path>,
        deadline: std::time::Duration,
        is_dir: impl Fn(&Path) -> bool + Clone + Send + 'static,
    ) -> Self {
        let mut asked = std::collections::HashSet::new();
        let (answers, answered) = std::sync::mpsc::channel();
        for directory in directories {
            if !asked.insert(directory.to_path_buf()) {
                continue;
            }
            let directory = directory.to_path_buf();
            let answers = answers.clone();
            let is_dir = is_dir.clone();
            let spawned = std::thread::Builder::new()
                .name("crook-restore-stat".to_owned())
                .spawn(move || {
                    let there = is_dir(&directory);
                    // Nobody may be listening any more: the deadline passed.
                    let _ = answers.send((directory, there));
                });
            if let Err(error) = spawned {
                log::warn!("could not ask whether a restored directory is there: {error}");
            }
        }
        drop(answers);

        let until = std::time::Instant::now() + deadline;
        let mut present = std::collections::HashSet::new();
        let mut heard = 0;
        while heard < asked.len() {
            let left = until.saturating_duration_since(std::time::Instant::now());
            match answered.recv_timeout(left) {
                Ok((directory, there)) => {
                    heard += 1;
                    if there {
                        present.insert(directory);
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    log::warn!(
                        "{} restored directories did not answer within {:?}; their panes start \
                         where a new one does",
                        asked.len() - heard,
                        deadline
                    );
                    break;
                }
                // Every thread has answered or could not be started.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        Self(present)
    }

    /// Whether `directory` answered, and is one.
    fn holds(&self, directory: &Path) -> bool {
        self.0.contains(directory)
    }
}

impl LayoutCell {
    /// Writes a cell and every cell under it in pre-order, numbering its
    /// panes from `next` on in render order — the order
    /// [`TabSnapshot::panes`] is written in.
    fn record(node: &Node, into: &mut Vec<Self>, next: &mut usize) {
        match node {
            Node::Leaf(_) => {
                into.push(Self::Pane(*next));
                *next += 1;
            }
            Node::Branch(branch) => {
                into.push(Self::Split(SplitCell {
                    horizontal: branch.axis() == SplitAxis::Horizontal,
                    flex: node.flex(),
                    children: branch.children().len(),
                }));
                for child in branch.children() {
                    Self::record(child, into, next);
                }
            }
        }
    }

    /// The shape `cells` describe over the panes `ids` holds, by position,
    /// read no further than [`MAX_LAYOUT_CELLS`]. A position past the end
    /// names no pane, a branch the list runs out under keeps the cells it
    /// got, and [`PaneGroup::from_layout`] mends the rest.
    fn to_layout(cells: &[Self], ids: &[PaneId]) -> Option<Layout> {
        let mut cells = cells.iter().take(MAX_LAYOUT_CELLS);
        Self::read(&mut cells, ids).flatten()
    }

    /// The next cell and the cells under it: `None` when the list has run
    /// out, `Some(None)` for a pane that is not there.
    fn read<'a>(
        cells: &mut impl Iterator<Item = &'a Self>,
        ids: &[PaneId],
    ) -> Option<Option<Layout>> {
        Some(match cells.next()? {
            Self::Pane(position) => ids.get(*position).copied().map(Layout::Pane),
            Self::Split(split) => {
                let mut children = Vec::new();
                for _ in 0..split.children {
                    match Self::read(cells, ids) {
                        Some(child) => children.extend(child),
                        None => break,
                    }
                }
                Some(Layout::Split {
                    axis: if split.horizontal {
                        SplitAxis::Horizontal
                    } else {
                        SplitAxis::Vertical
                    },
                    flex: split.flex,
                    children,
                })
            }
        })
    }
}

/// The split's shape, or `None` for a value that is not one — see
/// [`TabSnapshot::layout`].
fn a_layout_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<LayoutCell>>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// A count of seconds, or `None` for any other value — see
/// [`PaneSnapshot::last_activity`].
fn seconds_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_u64())
}

/// A boolean, or `false` for any other value — see [`PaneSnapshot::muted`].
fn true_or_false<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_bool().unwrap_or(false))
}

/// A string, or `None` for any other value — see [`PaneSnapshot::agent`]
/// and [`PaneSnapshot::launcher`].
fn a_name_or_none<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(value.as_str().map(str::to_owned))
}

/// The line each restored agent is offered, by pane, in strip order.
///
/// Every pane that came back naming an agent — see
/// [`AgentSession::restored_agent`](crate::tab::AgentSession::restored_agent)
/// — is offered that agent's [`Resume::Last`] line, which goes back to the
/// most recent conversation in the pane's directory. Two or more panes of
/// one agent in one directory are each offered [`Resume::Pick`] instead,
/// because the directory is the only key there is and it names one
/// conversation where they had several — however each was started, since
/// the agent keeps its conversations in one place whatever ran it. `line`
/// answers what each form is spelled as, and a pane it has no answer for
/// is offered nothing. What it answers is run through the launcher the
/// agent was started with — see [`Launch::through_launcher`].
pub fn resume_offers(
    strip: &TabStrip,
    line: impl Fn(&str, Resume) -> Option<String>,
) -> Vec<(crate::tab::PaneId, String)> {
    let restored: Vec<(crate::tab::PaneId, &Launch, Option<&Path>)> = strip
        .panes()
        .filter_map(|(_, pane)| {
            let session = pane.session();
            Some((
                pane.id(),
                session.restored_agent.as_ref()?,
                session.working_directory.as_deref(),
            ))
        })
        .collect();

    restored
        .iter()
        .filter_map(|(pane, launch, directory)| {
            let sharing = restored
                .iter()
                .filter(|(_, other, there)| other.agent == launch.agent && there == directory)
                .count();
            let resume = if sharing > 1 {
                Resume::Pick
            } else {
                Resume::Last
            };
            Some((*pane, launch.through_launcher(line(launch.agent, resume)?)))
        })
        .collect()
}

/// One key of a session file, or its default with a line in the log naming
/// the key — see [`Session::salvage`]. A key that is not there is the
/// ordinary state of a file an older build wrote, and is not worth a line.
fn read_or_default<T: Default + for<'de> Deserialize<'de>>(
    document: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    path: &Path,
) -> T {
    let Some(value) = document.get(key) else {
        return T::default();
    };
    match serde_json::from_value(value.clone()) {
        Ok(read) => read,
        Err(error) => {
            log::warn!(
                "{} holds a `{key}` this build cannot read ({error}); using its default",
                path.display()
            );
            T::default()
        }
    }
}

/// Keeps a copy of a session file that did not read whole, as it was.
///
/// [`Session::salvage`] drops what it cannot read and the next save replaces
/// the file with one that parses, so without this the tab a build could not
/// read is gone with nothing to look at but a line in the log. The bytes go
/// untouched to `session-backups/session-<timestamp>.json` beside the file,
/// where the person — or the bug report — can still see them. The newest
/// [`BACKUPS_KEPT`] are kept and the rest removed.
///
/// Nothing here can stop the salvage: a directory that cannot be made or a
/// copy that cannot be written is a line in the log, and the tabs that *did*
/// read still come back.
fn back_up_unreadable(bytes: &[u8], path: &Path) {
    let Some(directory) = path.parent() else {
        return;
    };
    let directory = directory.join(BACKUP_DIRECTORY);
    if let Err(error) = ensure_directory(&directory) {
        log::warn!("could not keep a copy of {}: {error:#}", path.display());
        return;
    }

    // Second resolution, because two salvages of one file inside a second
    // are the same bytes, and a name that sorts as a date is what lets the
    // pruning below tell the oldest copy by name alone.
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let backup = directory.join(format!("session-{stamp}.json"));
    if let Err(error) = fs::write(&backup, bytes) {
        log::warn!(
            "could not keep a copy of {} at {}: {error}",
            path.display(),
            backup.display()
        );
        return;
    }
    log::warn!(
        "{} could not be read whole; a copy is kept at {}",
        path.display(),
        backup.display()
    );
    prune_backups(&directory);
}

/// Removes every backup but the newest [`BACKUPS_KEPT`].
///
/// Newest by name rather than by modification time: the names are dates in
/// an order-preserving spelling, and a name survives a copy or a restore of
/// the configuration directory where a timestamp does not.
fn prune_backups(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut backups: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("session-") && name.ends_with(".json"))
        })
        .collect();
    backups.sort();
    for stale in backups.iter().rev().skip(BACKUPS_KEPT) {
        // A copy that will not go is not worth a line: the next backup tries
        // again, and three files nobody can delete are not a problem this
        // code can solve.
        let _ = fs::remove_file(stale);
    }
}

/// Where the session file beside a settings file lives.
///
/// The two are one directory's: a window that reads its settings from a
/// scratch directory — a test's — writes its session there too, and never
/// into the real one's place. For the settings a person actually has, this
/// is the session file in [`crate::settings::config_directory`].
pub fn session_path_beside(settings: &Path) -> PathBuf {
    settings.with_file_name(SESSION_FILE)
}

/// The hold one window has on the session file, for as long as it is open.
///
/// An advisory lock on [`LOCK_FILE`], taken through the standard library:
/// `flock` on macOS and Linux, `LockFileEx` on Windows. The lock belongs to
/// the open file this holds, so it goes when the window goes, however that
/// happens. Dropped with the window, or released by the system when the
/// process ends without running another line, as after a kill or a crash.
/// A window that crashed never leaves the next one locked out.
#[derive(Debug)]
pub struct Lock {
    /// Never read. Keeping it open is what holds the lock.
    _file: fs::File,
}

/// Makes this window the one that keeps the session file at `session`,
/// unless another open window already does.
///
/// `Ok(None)` when another window holds the lock. An error when there is no
/// way to ask: the folder cannot be made, or the file system keeps no locks.
/// The caller then keeps the file the way every window did before there was
/// a lock.
pub fn claim(session: &Path) -> Result<Option<Lock>> {
    let path = session.with_file_name(LOCK_FILE);
    if let Some(directory) = path.parent() {
        ensure_directory(directory)?;
    }
    // Open for writing as well as reading, although nothing is written. NFS
    // on Linux carries `flock` to the server as a byte-range lock, and it
    // refuses an exclusive lock on a file opened only for reading.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .with_context(|| format!("could not open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(Lock { _file: file })),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("could not lock {}", path.display()))
        }
    }
}

/// Waits, for a few seconds at most, until nothing holds the lock on the
/// session file at `session`, and says whether that happened.
///
/// For a test that closes the window keeping the file and then needs the
/// next one to find it free. In a test process the lock can outlive the
/// window for a moment: every other test that starts a shell forks this
/// process, and a child holds a copy of each open file — this lock's
/// included — until it replaces itself with the shell, and a pty's child
/// closes every other descriptor it has before it does, which is not quick.
/// A window of Crook has no such neighbours, and its lock goes with its
/// process.
///
/// The look takes the lock itself for an instant, and a fork in that instant
/// would hold it again; that is microseconds against the milliseconds a
/// child takes to let go, which is the race this waits out.
#[cfg(test)]
pub(crate) fn wait_until_free(session: &Path) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if matches!(claim(session), Ok(Some(_))) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
