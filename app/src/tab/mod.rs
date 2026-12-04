//! The tab model: what a tab is, and every legal mutation of the strip.
//!
//! Nothing here draws, and nothing here names a UI type. That is the point:
//! the cases that actually break a tabbed terminal — closing the active tab,
//! closing the one before it, moving the first tab further left — are tested
//! in microseconds with no window, no GPU and no fonts.
//!
//! Two decisions shape everything below, and both are answers to bugs Warp is
//! living with today.
//!
//! **Actions carry a [`TabId`], never a position.** Warp's tab actions carry a
//! `usize` captured in a render closure, and its drag handler carries a
//! twenty-five line comment about what follows: a mutation between render and
//! event delivery leaves that index pointing at an innocent neighbour. One
//! `index_of` lookup over a vector of fewer than twenty entries removes the
//! entire class of bug, and it costs nothing at this size.
//!
//! **The vector is private and there is exactly one mutation path.** Warp's is
//! `pub(crate)` and is read and written directly across 29k lines of one file,
//! which is how it grew four separately-written and mutually-inconsistent
//! repairs of the active index. Here every mutation ends in one private
//! helper that re-finds the active tab *by identity*.
//!
//! A tab holds a [`PaneGroup`] rather than a session, so the same two rules
//! hold one level down: the `pane` module is the strip's shape again, over
//! panes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Instant, SystemTime};

use crook_terminal::AgentReport;

use crate::forge::{CheckError, Found};
use crate::git::BranchAtWork;
use crate::settings::Granularity;

pub(crate) mod emoji;
mod emoji_data;
mod group;
mod pane;
mod remote;

#[cfg(test)]
mod tests;

pub use group::{GroupId, TabGroup};
pub use pane::{
    DEFAULT_FLEX, Direction, Layout, Node, Pane, PaneEffect, PaneGroup, PaneId, PanePlace,
    SplitAxis,
};
pub use remote::{Remote, on_this_machine};

/// A tab's identity, stable for as long as the tab exists.
///
/// Ids are minted from a process-wide counter and never reused, so an action
/// naming a tab that has since been closed resolves to nothing rather than to
/// whoever moved into its slot.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TabId(u64);

impl TabId {
    /// Mints an id no other tab in this process will ever have.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The number behind it, for the one thing that needs to write an id down.
    ///
    /// The command palette hands a row's subject to the action that runs it as
    /// a string — see [`Host::say`](crate::plugin::Host::say) — so a row about
    /// a tab has to be able to say which tab. There is deliberately no way
    /// back: an id is minted by [`Self::next`] or it is a tab that exists,
    /// and whoever printed one looks it up again by walking the strip.
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

/// What the agent behind a tab is doing.
///
/// A tab of agents wants a status at a glance far more than a tab of shells
/// does, so this drives a dot in the tab bar. It is derived once, when the
/// agent reports, and never recomputed by the renderer: Warp's indicator
/// ladder walks the whole conversation on every tab on every frame.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum AgentStatus {
    /// Waiting for a prompt.
    #[default]
    Idle,
    /// Working, with no attention needed.
    Running,
    /// Stopped, waiting on a person — an approval or an answer.
    NeedsInput,
    /// Stopped because something went wrong.
    Failed,
}

impl From<AgentReport> for AgentStatus {
    fn from(report: AgentReport) -> Self {
        match report {
            AgentReport::Idle => Self::Idle,
            AgentReport::Running => Self::Running,
            AgentReport::NeedsInput => Self::NeedsInput,
            AgentReport::Failed => Self::Failed,
        }
    }
}

impl AgentStatus {
    /// A word for this status, for the tab body's status line.
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::NeedsInput => "needs input",
            Self::Failed => "failed",
        }
    }

    /// What a program says it is doing in its own terminal title — or
    /// `None` for a title that says nothing of it. `agent` is the agent the
    /// pane is running, by the name [`crate::agent::program_of`] gives it.
    ///
    /// Three agents say it there, which is a status reaching the pane with
    /// nothing installed, so a row is right about an agent nobody has set
    /// Crook's hooks up for:
    ///
    /// - Claude Code puts a glyph in front of every title it sets: `✳`
    ///   while it waits for a prompt, and a half-filled circle that turns
    ///   while it works.
    /// - Gemini CLI puts a glyph and two spaces in front of its words: `◇`
    ///   ready, `✦` at work (with its thought, when it shows one), `⏲` at
    ///   work on a command it is waiting on, and `✋` stopped for an
    ///   approval. Then the folder, in brackets, and spaces to 80 columns.
    /// - Codex blinks `[ ! ] Action Required` and `[ . ] Action Required`
    ///   in front of the folder while it waits for an approval, turns a
    ///   braille spinner there while it works — or wherever its
    ///   `tui.terminal_title` puts the spinner, a word of its own between
    ///   spaces — and leaves the folder alone at rest, and while it works
    ///   too when its animations are off
    ///   (`[tui] animations = false`), which takes the spinner away and
    ///   leaves the question standing still.
    ///
    /// The braille frames are codex's only in a pane that runs codex: every
    /// build tool draws the same ones, which would make each `npm install`
    /// an agent. So is the bare folder, which anywhere else is any title at
    /// all. The rest are nobody else's, and are read wherever they come
    /// from — codex run through `npx`, an alias or `ssh` included.
    ///
    /// Answered with the name the title gives the row besides. Claude
    /// Code's is the title its glyph was in front of: the row draws its
    /// status already, and a glyph turning in front of the name said it
    /// twice and moved the name as it turned. Gemini CLI's and codex's give
    /// `None`, and the pane keeps the name it has — the prompt a hook named
    /// it after, or the command it runs: what follows their status is the
    /// folder, which the row shows already, or a thought Gemini has for a
    /// moment. See [`TitleSays`].
    pub fn from_title<'title>(
        title: &'title str,
        agent: Option<&str>,
    ) -> Option<TitleSays<'title>> {
        let glyph = title.chars().next()?;
        let rest = &title[glyph.len_utf8()..];
        if let Some(status) = Self::from_claude_title(title) {
            return Some(TitleSays {
                status,
                name: Some(rest.trim_start()),
                outright: true,
            });
        }
        let gemini = match glyph {
            '\u{25c7}' => Some(Self::Idle),
            '\u{2726}' | '\u{23f2}' => Some(Self::Running),
            '\u{270b}' => Some(Self::NeedsInput),
            _ => None,
        }
        .filter(|_| rest.starts_with("  "));
        let codex_asks = ["[ ! ] Action Required", "[ . ] Action Required"]
            .iter()
            .any(|blink| title.starts_with(blink));
        let (status, outright) = match gemini {
            Some(status) => (status, true),
            None if codex_asks => (Self::NeedsInput, true),
            None if agent == Some("codex") => {
                let frame = |word: &str| {
                    let mut characters = word.chars();
                    matches!(
                        (characters.next(), characters.next()),
                        (Some('\u{2800}'..='\u{28ff}'), None)
                    )
                };
                if title.split_whitespace().any(frame) {
                    (Self::Running, true)
                } else {
                    (Self::Idle, false)
                }
            }
            None => return None,
        };
        Some(TitleSays {
            status,
            name: None,
            outright,
        })
    }

    /// What Claude Code's own glyph at the front of `title` says: idle for
    /// its `✳`, running for its turning half-filled circle, and `None` for
    /// any other title.
    ///
    /// Apart from [`Self::from_title`] because a question its hook asked is
    /// ended by Claude Code's glyph and by nobody else's: Gemini CLI's `✦`
    /// says running too, and says nothing about a Claude Code dialog. See
    /// `Asks::titled`.
    pub fn from_claude_title(title: &str) -> Option<Self> {
        match title.chars().next()? {
            '\u{2733}' => Some(Self::Idle),
            '\u{25d0}'..='\u{25d3}' => Some(Self::Running),
            _ => None,
        }
    }
}

/// What a program's terminal title says of it, as
/// [`AgentStatus::from_title`] reads it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TitleSays<'title> {
    /// What the program is doing.
    pub status: AgentStatus,
    /// The name the title gives the row, or `None` for a title that says
    /// the status and nothing more, where the row keeps the name it has.
    pub name: Option<&'title str>,
    /// Whether the title says the status in so many words. Every one does
    /// but codex's bare folder, which says idle only by showing no spinner
    /// and no question — and codex shows that same folder while it works
    /// when its animations are off. So the folder ends a turn the spinner
    /// said, but not a question: after an approval codex works on, and a
    /// folder there says only that the question is over. See
    /// `Workspace::title_reported`.
    pub outright: bool,
}

/// What asked for a look at a pane while nobody was giving it one.
///
/// The cause rides with the flag rather than beside it, so that a row's menu
/// can say *why* the row is amber — "the bell rang" and "the agent stopped"
/// are answered differently by the person reading them — and so that the
/// two can never disagree: attention that is set has a cause, and attention
/// that is cleared has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    /// The shell rang the bell in a pane without the keyboard.
    Bell,
    /// The agent's status changed to something other than running, in a
    /// pane without the keyboard.
    StatusChange,
    /// A program in a pane without the keyboard sent one of the
    /// notifications other terminals show — OSC 9, 777 or 99 — and this is
    /// what it said, on one line.
    ///
    /// The words ride with the flag for the reason the cause does: they
    /// are what the look is being asked for, so they go when the look is
    /// given and never linger on a row somebody has already read.
    Notification(String),
    /// An agent's permission hook asked, through Crook, in a pane without
    /// the keyboard: see [`AgentSession::asking`].
    Asked,
}

/// Where a session's status came from.
///
/// The one fact the dot cannot show: an idle row is idle because nothing has
/// ever reported, because the agent said it was done, or because the shell's
/// `D` ended a command whose agent never got to say. The instant is read when
/// the row's menu asks and never ticks — the window keeps no idle timer, and
/// "2 minutes ago" is a subtraction at the moment somebody looks.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StatusSource {
    /// Nothing has reported. The status is the default, or what a session
    /// file or a fixture seeded.
    NoReport,
    /// The agent said so, at this instant.
    Agent(Instant),
    /// The command the agent was ended and took its last report back, at
    /// this instant. See `Emulator::settle_agent` in `crook_terminal` for a
    /// hook's report, and `Workspace::take_back_a_running_title` for a
    /// running or a question the title said, or the idle its question left
    /// ([`Self::TitleStoppedAsking`]) — which a cleared title takes back
    /// too, since that is how Claude Code and Gemini CLI leave.
    CommandEnded(Instant),
    /// The program's terminal title said so, at this instant. See
    /// [`AgentStatus::from_title`].
    Title(Instant),
    /// The program's terminal title has said since this instant that an
    /// agent is there and at rest, and has not yet said it is at work: the
    /// `✳` Claude Code draws from the moment it starts, before anybody has
    /// asked it anything, and Gemini CLI's `◇` and codex's bare folder. No
    /// report of idle — the idle is the one the pane already had, and `crook
    /// pane wait --until idle` is not answered by it — but word that an agent
    /// is in the pane, which is where the Changes column sends a review. See
    /// `Workspace::title_reported`.
    TitleAtStart(Instant),
    /// The program's terminal title stopped asking the question it had
    /// asked, at this instant, and has not said since whether the agent is
    /// at work. The status is idle, so the row is no longer amber and no
    /// longer counted as waiting, but it is no report of idle: an approval
    /// is answered by the person and the agent gets on with the turn, and
    /// a title that says nothing more — codex's folder with its animations
    /// off, its spinner where the pane runs it through `sh -c`, an alias or
    /// `ssh` — cannot tell that from a turn that ended. So `crook pane wait
    /// --until idle` is not answered by it, and `crook events --follow` is
    /// not told it, until the end of the agent's command turns it into a
    /// [`Self::CommandEnded`], which both take. See
    /// `Workspace::title_stopped_asking`.
    TitleStoppedAsking(Instant),
    /// The program's terminal title said this status at this instant, in a
    /// pane whose hooks report, at a moment none of their events marks.
    ///
    /// Claude Code runs no hook when Esc interrupts a turn, so the `✳` it
    /// goes back to is the only word that the running its hooks said is
    /// over, and an idle with this source is that. It is no report of idle,
    /// though: Claude Code draws the same `✳` the moment it opens a
    /// permission dialog, six seconds before the notification that asks. So
    /// `crook pane wait --until idle` is not answered by it, `crook events
    /// --follow` is not told it, it asks for no look and posts no notice, and
    /// the hook's report after it is news even when that report is idle too.
    /// A title at work again takes it back as a running with this source,
    /// which the next `✳` takes back in turn: the emulator passes on only a
    /// change, so a hook saying running once more under it is never heard.
    /// See `Workspace::title_reported`.
    TitleBetweenHooks(Instant),
}

/// A question an agent's permission hook is waiting on in the pane, as the
/// row shows it: mirrored from the window's questions — see
/// `control::ask` — each time one is held or ends, and nothing more.
///
/// Never written to the session file, and never what `pane.list`, `crook
/// pane wait` or `crook events` say: they read [`AgentSession::status`],
/// which the agent and its title write, and this is the window's own word
/// that a question is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asking {
    /// Which question it is, for how it ended once it has.
    pub id: crate::control::ask::AskId,
    /// What the agent calls itself: `Claude Code`.
    pub agent: &'static str,
    /// The agent's name for the tool it asks to use: `Bash`.
    pub tool: &'static str,
    /// What it asks, in a line: see `control::ask::summary`. The command,
    /// so it goes on the row and nowhere that leaves the window.
    pub summary: String,
}

/// The pull request a session's work belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequest {
    /// Its address, which passed `crook_terminal::agent::pull_request_url` on
    /// the way in — https, and nothing in it a link opener could be tricked by.
    pub url: String,
    /// The branch the pane was on when the agent said it, read then — the
    /// branch being rebased, when a rebase had `HEAD` detached — and the
    /// repository it is a branch of.
    ///
    /// What the pull request is dropped against: a pane that has moved to
    /// another branch, or into another repository, is doing other work, and a
    /// link to the last branch's pull request on its row would be a claim
    /// about the new one — see [`PullRequest::is_left_for`]. Read from
    /// `HEAD` at the moment of the report rather than taken from the row's
    /// git facts, which are up to a poll old — an agent that makes a branch,
    /// pushes it and opens its pull request inside one poll would otherwise
    /// have it recorded against the branch it started on, and dropped the
    /// moment the poll caught up.
    pub branch: Option<BranchAtWork>,
    /// What the last "Check pull request" press found, until the next one.
    pub check: Option<PullRequestCheck>,
}

impl PullRequest {
    /// A pull request at `url`, reported while the pane was on `branch`,
    /// not yet checked.
    pub fn new(url: String, branch: Option<BranchAtWork>) -> Self {
        Self {
            url,
            branch,
            check: None,
        }
    }

    /// Whether a pane whose work is now on `now` has left the branch this
    /// pull request was reported on — and so whether it should go.
    ///
    /// Another branch has. So has another repository, whatever its `HEAD`
    /// says — a submodule, checked out detached as one usually is, or a
    /// repository with a branch of the same name — and so has no repository
    /// at all. A detached `HEAD` in the same repository is not known to have:
    /// a checkout of a commit to look at it, a bisect, names no other branch,
    /// and a pull request dropped then is dropped for good, because nothing
    /// says it again when the branch comes back — the hook reports the
    /// address `gh pr create` printed, and a branch coming back runs no `gh
    /// pr create`. A rebase's detached `HEAD` does not get here as one at
    /// all: [`crate::git::branch_at_work`] reads it as the branch being
    /// rebased.
    pub fn is_left_for(&self, now: Option<&BranchAtWork>) -> bool {
        match (self.branch.as_ref(), now) {
            (None, None) => false,
            (Some(then), Some(now)) if then.is_same_repository(now) => {
                !now.head.is_detached() && now.head != then.head
            }
            _ => true,
        }
    }
}

/// Where a press of "Check pull request" has got to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRequestCheck {
    /// `gh` has been asked and has not answered.
    Asking,
    /// It answered.
    Answered(Found),
    /// It could not, and this is why.
    Failed(CheckError),
}

impl PullRequestCheck {
    /// The line the card prints for it.
    pub fn summary(&self) -> String {
        match self {
            Self::Asking => "Checking\u{2026}".to_owned(),
            Self::Answered(found) => found.summary(),
            Self::Failed(error) => error.to_string(),
        }
    }
}

/// The agent session a pane is a window onto.
///
/// Warp's tab points at a `ViewHandle<PaneGroup>` whose panes hold views,
/// which is why its tab struct has no title and every accessor threads a
/// context. A Crook pane is exactly one agent, so the session is owned inline
/// and read directly.
///
/// It deliberately has no id of its own. Carrying one would mean carrying the
/// invariant that it equals its pane's, and a session is reachable as `&mut`
/// from the agent-progress path — so the invariant would be one field
/// assignment away from being false, and `index_of` would then resolve to the
/// wrong pane. One identity, owned by [`Pane`], cannot disagree with itself.
#[derive(Clone, Debug)]
pub struct AgentSession {
    /// The name the session was created with. Never empty.
    pub title: String,
    /// What the agent has called its own work, once it has called it
    /// something. This is what makes a tab of agents rename itself with no
    /// rename plumbing at all.
    pub derived_title: Option<String>,
    /// What a person called it, if they have said.
    ///
    /// Beats the agent's own name and never the other way round, which is the
    /// whole of what renaming means: an agent that renames its work every few
    /// turns would otherwise take the name back within the minute, and a
    /// person who typed one would have no way to make it stick. Warp draws the
    /// same line with `custom_title` over its own derived one.
    ///
    /// `None` is "nobody has said", and it is what a rename to nothing goes
    /// back to — a person who empties the field is asking for the name they
    /// had before they touched it, not for a row with no name.
    pub custom_title: Option<String>,
    /// What the agent is doing right now, as it last said.
    ///
    /// Written by the agent's own report and by the shell's marks when the
    /// command the report came from ends — never by a person looking at the
    /// tab, which is what [`Self::attention`] is for. An agent that is
    /// waiting for an answer is still waiting after somebody has glanced at
    /// its row.
    pub status: AgentStatus,
    /// What the agent said it is waiting for, while it is waiting.
    ///
    /// The one thing [`Self::status`] cannot say: `needs-input` is a stop,
    /// and this is the question — "run `rm -rf build`?" — so a person
    /// reading the row knows whether to come now or later without switching
    /// to the tab to find out. `failed` is a stop too, and this is what went
    /// wrong — "You've hit your limit · resets 5pm" — which decides the same.
    /// Written with the report that brought it and only with a `NeedsInput`
    /// or a `Failed`; any other status, including the idle the shell's marks
    /// report when the command ends, takes it with it, because a question
    /// the agent has stopped asking is not one to keep showing.
    pub message: Option<String>,
    /// Where [`Self::status`] came from, and when.
    ///
    /// Written with every report and every settle, and read by exactly one
    /// thing: the row's "Why this status" entry, which is the place a person
    /// goes when the dot is amber and nothing says why.
    pub source: StatusSource,
    /// Whether something happened here while nobody was looking, and what.
    ///
    /// The bell in a pane without the keyboard, a notification sent there,
    /// or a status that changed there to anything but running: a person who
    /// walked away from a tab wants to know its agent stopped, whatever it
    /// stopped for. Cleared by looking — every focus change runs `attend` —
    /// because attention is a fact about the person and not about the work,
    /// which is the whole reason it is not folded into [`Self::status`].
    pub attention: Option<Attention>,
    /// Whether a person asked to be brought back here.
    ///
    /// "Mark as waiting" on the row: somebody glanced at a tab, decided to
    /// come back to it later, and wants the row to say so until they do.
    /// A second flag rather than [`Self::attention`] set by hand, because
    /// the two are cleared by different things. Attention is about the work
    /// and goes the moment the pane is looked at or the agent gets on with
    /// it; this is about the person, and neither of those is the person
    /// coming back — so it outlives both, and only arriving at the pane
    /// clears it. The same command clears it early, by name.
    pub marked: bool,
    /// Whether a person asked not to be told about this pane.
    ///
    /// "Mute" on the row, a chat list's: the pane goes on as it was, and
    /// stops calling for anybody. What happens in it no longer lifts its tab
    /// in a list sorted by activity ([`Self::touch`]), posts nothing to the
    /// desktop, and is counted in no chip, title or heading; its row still
    /// wears the badge for news nobody has read, in grey. A question is not
    /// silenced on the row — the agent is stopped until it is answered, and
    /// a row that hid that would hide the one thing that cannot wait — only
    /// in the desktop's notice of it. Kept in the session file, and cleared
    /// by the same command.
    pub muted: bool,
    /// Where the agent is working.
    ///
    /// Seeded from the process's own directory, because that is where a
    /// session started from Crook actually runs and there is nothing else true
    /// to say yet. An agent runtime that chooses a directory sets this, and
    /// every git fact a row shows is looked up by it.
    ///
    /// `None` when the process has no readable working directory at all — a
    /// directory deleted out from under it — in which case a row falls back to
    /// the session title. And `None` while the shell is on another machine,
    /// which is what keeps every reader of this field off this machine's disk
    /// for it: see [`Self::remote`].
    pub working_directory: Option<PathBuf>,
    /// The machine the pane's shell is on, and the directory it is in there,
    /// when that machine is not this one.
    ///
    /// Written when the shell reports a directory under another host's name —
    /// the far side of an `ssh`, the inside of a container — and taken off
    /// when it reports one here again, through [`Self::set_remote`] and
    /// [`Self::set_local_directory`], which keep the two fields from both
    /// being set. A pane with this has no [`Self::working_directory`], so
    /// nothing reads git, the Changes column, the worktree menu, a plugin's
    /// Where answer or a new tab's directory from a path that names another
    /// machine's directory and, here, this machine's checkout of something
    /// else. The row prints the host and the path instead — see
    /// [`Self::shown_directory`].
    pub remote: Option<Remote>,
    /// The pull request this session's work belongs to, as its agent said.
    ///
    /// Written by the agent, over its own terminal — `crook --agent running
    /// --pull-request <url>`, or the hook after a `gh pr create` — and by
    /// nothing else. Warp's PR link comes out of `gh pr view` run for every
    /// row on a timer; Crook asks no forge to find one, because the agent that
    /// opened the pull request already knows which it is. It goes when the
    /// pane's branch does — see [`PullRequest::branch`] — and the "Show: PR
    /// link" toggle governs whether the row's chip shows it.
    pub pull_request: Option<PullRequest>,

    /// The command the pane is running, or `None` at a prompt.
    ///
    /// Reported off the open block's OSC 133 marks. It is a *name*, not state:
    /// the dot already says whether something is running, and this says what.
    /// Written through [`Self::set_running_command`].
    pub running_command: Option<String>,
    /// The agent this pane was running when the window it came back from
    /// was closed, by its program's name and what it was started through,
    /// until anything runs here.
    ///
    /// Set by a restore and by nothing else, and only for a pane whose
    /// directory came back: the process is gone, but the conversation is
    /// still on disk, keyed by that directory, and this is what lets the
    /// pane offer it back. Kept until a command runs — the resume line, or
    /// whatever a person runs instead, seen running or only seen finishing
    /// (see [`Self::command_finished`]) — so that a window closed again before
    /// anybody pressed Enter still remembers what it was offering, rather
    /// than the first save after the restore writing the agent out of the
    /// file.
    pub restored_agent: Option<crate::agent::Launch>,

    /// The question the agent's permission hook is waiting on here, while
    /// the window holds one it shows at once: see [`Asking`].
    ///
    /// The row's dot says needs input for as long as it is set, from the
    /// moment the hook asks — six seconds before the notification that would
    /// say so — whatever [`Self::status`] says. That stays what the agent
    /// and its title said, so nothing that reads it is told of a question
    /// it was not told of before.
    pub asking: Option<Asking>,

    /// Which pane opened this one through `crook tab new`, when one did.
    ///
    /// `None` for every pane a person opened. It is what the row's card and
    /// its "Why this status" say — a tab nobody in the room opened is one a
    /// person should be able to trace — and what the spawn budget is counted
    /// by: see [`crate::control::spawn`]. Not saved with the session: the
    /// pane it names is gone when the window is, and the pane that comes back
    /// in its place was opened by the restore.
    pub spawned_by: Option<Lineage>,

    /// When something last happened here that a person would call news: a
    /// command or a turn they started, or the agent stopping, asking,
    /// failing, ringing or sending a notification.
    ///
    /// What "Sort by recent activity" orders the list by and the time a row
    /// prints while it does — a chat list's rule, where the conversation
    /// somebody last spoke in is the one on top. Not output: an agent at work
    /// writes without pause, and a list ordered by that would never hold
    /// still. Not a look either, which is news to nobody. The wall clock
    /// rather than an [`Instant`], because it is printed as a time of day and
    /// kept in the session file. Written through [`Self::touch`].
    pub last_activity: Option<SystemTime>,
}

/// Where a pane opened by `crook tab new` came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lineage {
    /// The pane that asked for it.
    pub caller: PaneId,
    /// The pane a person opened that the chain of asking began at: the
    /// caller itself, or the root the caller's own lineage names. What the
    /// budget is counted against, so that a worker opening workers spends its
    /// root's tabs rather than a budget of its own.
    pub root: PaneId,
    /// What the caller's row was called when it asked, for the card. Kept
    /// rather than looked up, because the caller can close and its worker is
    /// still the one it opened.
    pub title: String,
}

/// Where a session starts when nobody named a directory.
///
/// `current_dir` is the honest answer whenever Crook was started from a shell:
/// a new tab opens where the last one was. It is the wrong answer exactly once,
/// and on the platform it matters most — a macOS app opened from the Dock, the
/// Finder or Spotlight is launched by LaunchServices with `/` as its working
/// directory, and nothing in the process can tell that apart from somebody
/// having genuinely run `cd /` first.
///
/// So `/` becomes the home directory, which is where Terminal.app, iTerm2 and
/// every other Mac terminal opens. The cost is that `cd / && crook` starts in
/// `~` instead of `/`; the thing it buys is that a tab in a Dock-launched
/// Crook no longer says it is working in the root of the disk.
///
/// Unless the directory was named: `--working-directory /` — a file
/// manager's "Open terminal here" on the root of the disk — says in so many
/// words where to start, and is no Dock launch. See [`start_in`].
fn starting_directory() -> Option<PathBuf> {
    resolve_starting_directory(
        std::env::current_dir().ok(),
        std::env::home_dir(),
        DIRECTORY_WAS_NAMED.load(Ordering::Relaxed),
    )
}

/// Whether the directory Crook runs in is one the command line named.
static DIRECTORY_WAS_NAMED: AtomicBool = AtomicBool::new(false);

/// Moves Crook into the directory the command line named, and says it was
/// named, so every session starts in it even when it is the root of a disk.
///
/// One function rather than a move and a flag set beside it, so that the two
/// cannot come apart: the move without the flag opens `--working-directory /`
/// in the home directory, and nothing that opens a window is run by a test
/// that would notice. Once, by the window a launcher opened with
/// `--working-directory`, before its first pane starts.
pub(crate) fn start_in(directory: &Path) -> std::io::Result<()> {
    std::env::set_current_dir(directory)?;
    DIRECTORY_WAS_NAMED.store(true, Ordering::Relaxed);
    Ok(())
}

/// The rule itself, with its inputs handed in so it can be tested.
///
/// A root directory has no parent, which is the whole of the test: `/` on Unix
/// and `C:\` on Windows both answer `None` there, and neither is a place
/// somebody meant to start working in — unless they `named` it.
fn resolve_starting_directory(
    here: Option<PathBuf>,
    home: Option<PathBuf>,
    named: bool,
) -> Option<PathBuf> {
    let here = here?;
    if here.parent().is_none() && !named {
        return home.or(Some(here));
    }
    Some(here)
}

impl AgentSession {
    /// A fresh idle session named `title`, working where Crook is.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            derived_title: None,
            custom_title: None,
            status: AgentStatus::default(),
            message: None,
            source: StatusSource::NoReport,
            attention: None,
            marked: false,
            muted: false,
            working_directory: starting_directory(),
            remote: None,
            pull_request: None,
            running_command: None,
            spawned_by: None,
            restored_agent: None,
            asking: None,
            last_activity: None,
        }
    }

    /// Records that something happened here at `at`: see
    /// [`Self::last_activity`].
    ///
    /// Never backwards. The wall clock can be set back under a running
    /// window, and a tab that had news after another must not sort under it
    /// for that.
    ///
    /// Nothing is recorded for a [muted](Self::muted) pane: the time is what
    /// lifts its tab, and a muted tab keeps its place.
    pub fn touch(&mut self, at: SystemTime) {
        if self.muted {
            return;
        }
        if self.last_activity.is_none_or(|last| last < at) {
            self.last_activity = Some(at);
        }
    }

    /// Whether `other` says everything this does, if perhaps not at the same
    /// instant: every field the same, and the status from the same source.
    ///
    /// What a report is asked before the window is rebuilt for it — see
    /// `Workspace::update_session`. The instant a [`StatusSource`] carries is
    /// read only as a subtraction at the moment "Why this status" is drawn,
    /// so an agent saying running again around every tool it calls has
    /// changed nothing a frame would show. Where the status came from is what
    /// that panel says, and a change of it is a change.
    ///
    /// Every field is named rather than left to a `..`, so that a field added
    /// to the session is one this has to be told about.
    pub fn says_the_same_as(&self, other: &Self) -> bool {
        let Self {
            title,
            derived_title,
            custom_title,
            status,
            message,
            source,
            attention,
            marked,
            muted,
            working_directory,
            remote,
            pull_request,
            running_command,
            restored_agent,
            asking,
            spawned_by,
            last_activity,
        } = self;
        *title == other.title
            && *derived_title == other.derived_title
            && *custom_title == other.custom_title
            && *status == other.status
            && *message == other.message
            && std::mem::discriminant(source) == std::mem::discriminant(&other.source)
            && *attention == other.attention
            && *marked == other.marked
            && *muted == other.muted
            && *working_directory == other.working_directory
            && *remote == other.remote
            && *pull_request == other.pull_request
            && *running_command == other.running_command
            && *restored_agent == other.restored_agent
            && *asking == other.asking
            && *spawned_by == other.spawned_by
            && *last_activity == other.last_activity
    }

    /// Where the pane's shell last said it was, on whichever machine that is.
    ///
    /// What a row prints and a pane is named after, and never a directory to
    /// read a disk by: that is [`Self::working_directory`], which a pane on
    /// another machine does not have.
    pub fn shown_directory(&self) -> Option<&Path> {
        match &self.remote {
            Some(remote) => Some(&remote.directory),
            None => self.working_directory.as_deref(),
        }
    }

    /// [`Self::shown_directory`] as a row prints it: shortened against
    /// `home`, this machine's home directory, for a directory here — and as
    /// the far side said it for one on another machine, whose home this one
    /// cannot know.
    pub fn shown_path(&self, home: Option<&Path>) -> Option<String> {
        let home = home.filter(|_| self.remote.is_none());
        Some(crate::git::user_friendly_path(
            self.shown_directory()?,
            home,
        ))
    }

    /// The short name of [`Self::shown_directory`], which is what a row with
    /// no other name calls the session — see [`crate::git::directory_label`],
    /// and [`Self::shown_path`] for why another machine's is not `~`.
    pub fn directory_label(&self, home: Option<&Path>) -> Option<String> {
        let home = home.filter(|_| self.remote.is_none());
        crate::git::directory_label(self.shown_directory()?, home)
    }

    /// Records that the shell said it is in `directory`, on this machine.
    pub fn set_local_directory(&mut self, directory: PathBuf) {
        self.working_directory = Some(directory);
        self.remote = None;
    }

    /// Records that the shell said it is in a directory on another machine,
    /// which leaves the pane with no directory on this one.
    pub fn set_remote(&mut self, remote: Remote) {
        self.working_directory = None;
        self.remote = Some(remote);
    }

    /// The coding agent this pane is running, or was running when the window
    /// it came back from was closed, by its program's name — `claude`, never
    /// the prompt typed after it.
    ///
    /// What the session file remembers of a pane's process, and all it
    /// remembers but [`Self::launch`]'s launcher: see [`crate::session`].
    /// So `None` for an agent run where its resume line could not follow
    /// it — in another directory, in a sandbox — which the title is still
    /// read for: see [`crate::agent::program_of`].
    #[cfg(test)]
    pub fn agent(&self) -> Option<&str> {
        self.launch().map(|launch| launch.agent)
    }

    /// The same agent, with what it was started through when that was not
    /// its own name — `npx @google/gemini-cli` — which its resume line has
    /// to be run through too. See [`crate::agent::launch_of`].
    pub fn launch(&self) -> Option<crate::agent::Launch> {
        self.running_command
            .as_deref()
            .and_then(crate::agent::launch_of)
            .or_else(|| self.restored_agent.clone())
    }

    /// Records what the pane is running, answering whether that changed the
    /// agent it names or what it was started through — which is when the
    /// session file has something new to say.
    ///
    /// Any command at all ends [`Self::restored_agent`]: the conversation it
    /// named has been resumed, or the person has done something else with the
    /// pane, and either way the pane is no longer offering it.
    pub fn set_running_command(&mut self, command: Option<String>) -> bool {
        let before = self.launch();
        if command.is_some() {
            self.restored_agent = None;
        }
        self.running_command = command;
        before != self.launch()
    }

    /// Ends [`Self::restored_agent`] because a command finished in the pane,
    /// answering whether that changed the agent it names.
    ///
    /// [`Self::set_running_command`] alone is not enough. What a pane is
    /// running is read off it at rest, so a command that starts and ends
    /// between two reads — `cd`, `ls`, `git status` — is never seen running,
    /// and a pane that ran only commands like those would go on naming the
    /// agent, against whatever directory the `cd` left it in. The shell marks
    /// the end of every command, however quick, and that mark is what calls
    /// this — the mark of a command, that is: the one a shell sends for a line
    /// that ran nothing, ctrl-c at the prompt or an empty Enter, does not. An
    /// agent the pane is running now stays named.
    pub fn command_finished(&mut self) -> bool {
        let before = self.launch();
        self.restored_agent = None;
        before != self.launch()
    }

    /// What the tab bar should print: what a person called it, else the
    /// agent's own name for its work, else the name it was created with.
    pub fn display_title(&self) -> &str {
        self.name().unwrap_or(&self.title)
    }

    /// The name this session has of its own, if it has one at all.
    ///
    /// Read as a sentence, in the order a person would answer "what is that
    /// tab?": what somebody called it, else what the program running in it
    /// calls its work, else what it is running.
    ///
    /// `None` is the honest answer for a shell sitting at a prompt having done
    /// nothing yet, and it is not the same as [`Self::display_title`]'s
    /// fallback — a caller that can say something better than `agent 3` should,
    /// and the row does: see `RowFacts::resolve`, which puts the working
    /// directory here instead. What is left after that is a pane with no name,
    /// no program and nowhere to be, which is a test and a detached pane.
    pub fn name(&self) -> Option<&str> {
        self.custom_title
            .as_deref()
            .or(self.derived_title.as_deref())
            .or(self.running_command.as_deref())
    }

    /// What the row says on its second line in place of the table's: what
    /// a notification nobody has seen yet said, else the question the
    /// agent's hook is waiting on, else what a waiting agent said it asks.
    ///
    /// The notification first, because it is the newer of the two — a
    /// status change after it takes its place in [`Self::attention`] — and
    /// because it is the one a look will take away: once somebody has read
    /// it, the question the agent is still asking comes back. The hook's
    /// question before the agent's words, since it is the command itself and
    /// the agent's "Claude needs your permission" names nothing.
    pub fn row_message(&self) -> Option<&str> {
        match &self.attention {
            Some(Attention::Notification(message)) => Some(message),
            _ => self
                .asking
                .as_ref()
                .map(|asking| asking.summary.as_str())
                .or(self.message.as_deref()),
        }
    }

    /// Whether somebody should look here: the work asked, or the person did.
    ///
    /// The one question the row, the count and the menu's label all ask, so
    /// that a mark and a bell are the same colour on the row and the same
    /// word in the menu — the two flags differ in what clears them, never in
    /// what they mean to a person scanning the panel.
    pub fn asks_for_a_look(&self) -> bool {
        self.attention.is_some() || self.marked
    }

    /// Whether the pane is asking a person for something: its agent said it
    /// needs input, its hook is waiting on a question ([`Self::asking`]), or
    /// the person marked it to come back to.
    ///
    /// The amber half of [`Self::asks_for_a_look`]. The other half is news
    /// nobody has read — see [`Self::is_unread`] — and the two are told
    /// apart the way a chat list tells a mention from an unread message: an
    /// agent that finished while nobody looked is not waiting for anyone, and
    /// a row that says it is teaches a person to stop believing the amber.
    pub fn asks(&self) -> bool {
        self.status == AgentStatus::NeedsInput || self.asking.is_some() || self.marked
    }

    /// What the row's dot says, which is the status with two exceptions.
    ///
    /// A pane the person marked as waiting and that has no status of its own
    /// to show it with is shown as needing input: the mark is the person
    /// saying exactly that. And a question the agent's hook is waiting on
    /// ([`Self::asking`]) is needs input whatever the agent last said: its
    /// dialog is up, and the running its hooks said before it is over until
    /// it is answered.
    ///
    /// Attention alone changes nothing here. A bell, a notification or an
    /// agent that stopped behind the person's back is unread, not asking —
    /// the dot keeps saying what the agent said, and the row's badge says
    /// there is something to read. See [`Self::is_unread`].
    pub fn shown_status(&self) -> AgentStatus {
        match self.status {
            _ if self.asking.is_some() => AgentStatus::NeedsInput,
            AgentStatus::Idle if self.marked => AgentStatus::NeedsInput,
            status => status,
        }
    }

    /// The status a desktop notification is decided on: [`Self::shown_status`],
    /// but that a pane with no status of its own and something unseen in it
    /// counts as needing input.
    ///
    /// The row tells unread from asking; the desktop cannot. A notice is one
    /// line posted to somebody who is in another window, and "the agent
    /// stopped" and "the bell rang" are both worth that line — so what posts
    /// one is what posted one before the row learned the difference.
    pub fn notified_status(&self) -> AgentStatus {
        match self.shown_status() {
            AgentStatus::Idle if self.attention.is_some() => AgentStatus::NeedsInput,
            status => status,
        }
    }

    /// Whether this pane is waiting on the person who is not looking at it.
    ///
    /// The count in the window's title and the tab the "next waiting" chord
    /// goes to: something happened here unseen, the person marked it to come
    /// back to, or the agent said it needs input and is still saying so — or
    /// its hook is waiting on a question ([`Self::asking`]). `active` is
    /// whether the pane is the one being looked at — the one with the
    /// keyboard, in a window that has the desktop's — and a pane that is can
    /// wait for nobody.
    ///
    /// Either [`Self::is_asking`] or [`Self::is_unread_aloud`], and never
    /// both: a [muted](Self::muted) pane waits only while it asks, and its
    /// news stays on its own row.
    pub fn is_waiting(&self, active: bool) -> bool {
        self.is_asking(active) || self.is_unread_aloud(active)
    }

    /// Whether this pane is asking the person who is not looking at it for
    /// something: the amber wash on its row. See [`Self::asks`].
    pub fn is_asking(&self, active: bool) -> bool {
        !active && self.asks()
    }

    /// Whether something happened here that nobody has seen and that asks
    /// for nothing: the agent finished or failed, the bell rang, a
    /// notification arrived. The badge on its row.
    ///
    /// Not while the pane [`asks`](Self::asks): a question outranks the news,
    /// and the row says one thing at a time.
    pub fn is_unread(&self, active: bool) -> bool {
        !active && self.attention.is_some() && !self.asks()
    }

    /// Whether this pane is [unread](Self::is_unread) and may say so beyond
    /// its own row: in the header's chip, a folded heading's count, the
    /// window's title and the "next waiting" chord. A [muted](Self::muted)
    /// pane may not.
    pub fn is_unread_aloud(&self, active: bool) -> bool {
        !self.muted && self.is_unread(active)
    }

    /// Whether closing this pane would end work somebody has not finished
    /// with: the agent says it is running or waiting on a person, or the
    /// shell has a command open.
    ///
    /// Both, because each misses what the other sees. An agent started
    /// without `crook --agent-hooks` reports nothing and is still a command
    /// running; an agent in a shell with no command marks — one Crook has no
    /// snippet for, or one with the marks switched off — reports its status
    /// and opens no block. A build or an `ssh` session is work too, for the
    /// same reason a conversation is: the pane's pty ends it.
    ///
    /// [`Self::status`] and never [`Self::shown_status`], which turns a mark
    /// on an idle shell into a waiting dot. A shell at its prompt that
    /// somebody marked is not something a close can take away from anyone. A failed agent has
    /// stopped, and so has one that went idle.
    pub fn is_working(&self) -> bool {
        matches!(self.status, AgentStatus::Running | AgentStatus::NeedsInput)
            || self.running_command.is_some()
    }

    /// What a pull-request chip says: `PR #123` for a pull request on
    /// github.com, and the host with the number — `gitlab.com #42` — for
    /// anything else. See [`pull_request_label`].
    pub fn pull_request_label(&self) -> Option<String> {
        pull_request_label(&self.pull_request.as_ref()?.url)
    }
}

/// What a pull-request chip says for `url`, or `None` for an empty one.
///
/// The number is Warp's `github_pr_display_text_from_url` rule — split the
/// path on `/pull/`, take everything up to the next `/`, require a positive
/// run of digits — or, for a forge that spells a pull request otherwise
/// (GitLab's `/-/merge_requests/42`, Bitbucket's `/pull-requests/42`), the
/// path's last segment when that is one.
///
/// `PR #<n>` alone only for github.com. Anywhere else the chip names the
/// host, because the address is whatever a program in the pane wrote to its
/// terminal, and any program can write one: a bare `PR #12` for
/// `https://github.com.example.net/o/r/pull/12` would be a link that reads
/// as the agent's own and opens somebody else's server. The host is the one
/// a browser goes to, read as the URL standard reads an https address: after
/// any `user@`, and ended by a `\` as well as by a `/` — so
/// `https://attacker.example\@github.com/o/r/pull/12` is attacker.example's,
/// with `@github.com` the start of its path. Warp's fallback when it finds no
/// number is the whole address; this is the host, since an address is wider
/// than a row — the card prints the whole of it.
pub fn pull_request_label(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (authority, rest) = after_scheme.split_at(
        after_scheme
            .find(['/', '\\', '?', '#'])
            .unwrap_or(after_scheme.len()),
    );
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let path = rest.split(['?', '#']).next().unwrap_or_default();

    // Digits and nothing else: `parse` alone would take `+12`.
    let positive = |number: &&str| {
        number.bytes().all(|byte| byte.is_ascii_digit())
            && number.parse::<u64>().is_ok_and(|number| number > 0)
    };
    let pull = path
        .rsplit_once("/pull/")
        .map(|(_, tail)| tail.split('/').next().unwrap_or_default())
        .filter(positive);
    let number = pull.or_else(|| {
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(positive)
    });

    Some(if host.is_empty() {
        url.to_owned()
    } else if let Some(number) = pull.filter(|_| host.eq_ignore_ascii_case("github.com")) {
        format!("PR #{number}")
    } else if let Some(number) = number {
        format!("{host} #{number}")
    } else {
        host.to_owned()
    })
}

/// One tab: an identity and the panes it shows.
///
/// Deliberately tiny. It owns no hover state, no drag state and no active
/// flag — hover belongs to the view that renders it and is handed back each
/// frame, and activeness belongs to the strip, so "two tabs are active" is not
/// a representable state. This is Warp's `TabData`, which is likewise a pane
/// group and a handful of visual scraps.
///
/// Both fields are private, and that is load-bearing rather than tidy: a
/// public `id` is settable through the `&mut Tab` the agent-progress path
/// hands out, and two tabs sharing an id makes `index_of` resolve a close to
/// somebody else's tab.
///
/// A colour a person can put on a tab.
///
/// Six, which is Warp's count, and every one of them is *named* rather than
/// written down: what it resolves to is the theme's own terminal palette, so a
/// tab somebody made red in one theme is red in a theme written years later
/// and is legible in both. Naming a hex here would be the one thing this
/// application refuses to do anywhere else — see `crook_plugin_api`, where a
/// sandboxed plugin cannot name a colour at all.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TabColor {
    /// ANSI 1.
    Red,
    /// ANSI 2.
    Green,
    /// ANSI 3.
    Yellow,
    /// ANSI 4.
    Blue,
    /// ANSI 5.
    Magenta,
    /// ANSI 6.
    Cyan,
}

impl TabColor {
    /// Every colour a tab can be, in the order the menu offers them.
    pub const ALL: [Self; 6] = [
        Self::Red,
        Self::Green,
        Self::Yellow,
        Self::Blue,
        Self::Magenta,
        Self::Cyan,
    ];

    /// Which of the theme's bright terminal colours this is.
    ///
    /// The bright half rather than the normal one: these are a mark on a
    /// surface rather than text on a terminal background, and the normal half
    /// of a dark theme's palette is dim enough that two of them are hard to
    /// tell apart at the four pixels a stripe is.
    pub fn index(self) -> usize {
        match self {
            Self::Red => 1,
            Self::Green => 2,
            Self::Yellow => 3,
            Self::Blue => 4,
            Self::Magenta => 5,
            Self::Cyan => 6,
        }
    }

    /// What it is called in a session file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Green => "green",
            Self::Yellow => "yellow",
            Self::Blue => "blue",
            Self::Magenta => "magenta",
            Self::Cyan => "cyan",
        }
    }

    /// The colour of that name, if it is one of them.
    ///
    /// A name nothing matches is a tab with no colour rather than a refusal:
    /// the file is read at startup and nothing in it may cost a person their
    /// window.
    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|color| color.name() == name)
    }
}

/// The emoji a person chose for a tab, drawn at the head of its rows in
/// place of whatever would otherwise be there — the status disc, or a
/// plugin's mark.
///
/// One grapheme, kept inline so that [`TabAction`] stays `Copy`: a family
/// joined with zero-width joiners is the longest thing a person can mean by
/// "one emoji", and it fits in [`TabEmoji::CAPACITY`] bytes with room left.
/// Anything longer is refused rather than cut, because a cut grapheme is a
/// different picture or none.
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct TabEmoji {
    bytes: [u8; Self::CAPACITY],
    len: u8,
}

impl TabEmoji {
    /// How many bytes one fits in.
    pub const CAPACITY: usize = 32;

    /// The first grapheme of `text`, past any leading space, if there is one
    /// and it fits.
    ///
    /// Only the first, so a person who pasted two emoji, or an emoji and the
    /// space a picker put after it, gets the first rather than a refusal.
    pub fn new(text: &str) -> Option<Self> {
        use unicode_segmentation::UnicodeSegmentation;
        let grapheme = text.trim().graphemes(true).next()?;
        if grapheme.len() > Self::CAPACITY {
            return None;
        }
        let mut bytes = [0; Self::CAPACITY];
        bytes[..grapheme.len()].copy_from_slice(grapheme.as_bytes());
        Some(Self {
            bytes,
            len: grapheme.len() as u8,
        })
    }

    /// The grapheme itself.
    pub fn as_str(&self) -> &str {
        // Built only from a `&str`'s whole grapheme, so always UTF-8.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl std::fmt::Debug for TabEmoji {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TabEmoji").field(&self.as_str()).finish()
    }
}

/// The name is the tab's own and does not move as focus moves inside it,
/// because the panel's group header is what names a tab whose rows name its
/// panes. Deriving that header from the focused pane would rewrite the heading
/// every time someone clicked a row underneath it. It is Warp's `custom_title`
/// now that there is a rename flow — see [`Tab::set_name`] — and the name it
/// was born with is kept beside it so that taking a rename back has something
/// to go back to.
#[derive(Debug)]
pub struct Tab {
    id: TabId,
    name: String,
    /// Whether this tab is held at the front of the block it is in.
    ///
    /// A *block* is the run it belongs to — its group's, or the run of
    /// ungrouped tabs around it — and not the whole list, which is the one
    /// place Crook's pinning cannot be Warp's. Warp pins to the front of the
    /// strip because it has no groups; a group here is a contiguous block that
    /// says two checkouts are one piece of work, and pinning that emptied it
    /// from the middle would be pinning that takes a group apart.
    pinned: bool,
    /// The colour a person gave it, if they gave it one.
    ///
    /// Drawn as a stripe down the leading edge of its rows rather than on the
    /// status disc, which is already saying something: the disc is what the
    /// agent is doing, and a disc that carried a colour as well would be two
    /// meanings in one dot — a red tab and a failed agent telling the same
    /// story with the same pixels.
    color: Option<TabColor>,
    /// The emoji a person chose for it, if they chose one.
    ///
    /// A person's choice outranks a plugin's: the emoji plugin picks one per
    /// tab by a remainder, and the whole point of choosing is to overrule it.
    emoji: Option<TabEmoji>,
    /// The name it was opened with, which is what a rename undone returns to.
    ///
    /// Kept rather than derived, because there is nothing to derive it from: a
    /// tab's panes are renamed and split and closed independently of it, and
    /// by the time somebody empties the rename field the session this was
    /// taken from may not be in the tab any more.
    born_as: String,
    panes: PaneGroup,
    /// The group this tab belongs to, if it is in one.
    ///
    /// Warp's `TabData::group_id`, and it is one `Option` rather than a list
    /// of members held by the group for the reason [`group`] gives: the tabs
    /// are already an ordered vector, and a second list of the same tabs is a
    /// second answer to what order they are in.
    ///
    /// Private and written only by [`TabStrip`], which is the one thing that
    /// can keep a group's members contiguous while writing it.
    group: Option<GroupId>,
}

impl Tab {
    /// A tab over one new session named `title`.
    pub fn new(title: impl Into<String>) -> Self {
        let title = title.into();
        Self {
            id: TabId::next(),
            name: title.clone(),
            born_as: title.clone(),
            pinned: false,
            color: None,
            emoji: None,
            panes: PaneGroup::new(title),
            group: None,
        }
    }

    /// This tab's identity, for as long as it is open.
    pub fn id(&self) -> TabId {
        self.id
    }

    /// The group this tab is in, if it is in one.
    pub fn group(&self) -> Option<GroupId> {
        self.group
    }

    /// What the tab is called, whatever its panes are called.
    ///
    /// The name of the session it was opened for, which stays put when that
    /// session is split away, closed, or renamed by its agent. Warp's
    /// `should_show_tab_group_header` puts this above a tab's rows exactly
    /// when the rows cannot speak for the tab — for Crook, when the tab holds
    /// more than one pane.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Renames it, or takes a name back.
    ///
    /// `None` restores the name it was born with, which is where a rename to
    /// an empty field lands. Crate-private like everything else that changes
    /// what the strip draws: the way in from outside is `TabStrip::apply`.
    pub(crate) fn set_name(&mut self, name: Option<String>) {
        self.name = name.unwrap_or_else(|| self.born_as.clone());
    }

    /// Whether it is held at the front of its block.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// The colour a person gave it.
    pub fn color(&self) -> Option<TabColor> {
        self.color
    }

    /// The emoji a person chose for it.
    pub fn emoji(&self) -> Option<TabEmoji> {
        self.emoji
    }

    /// Puts back the pin, the colour and the emoji a session file recorded.
    ///
    /// One method for both, and only for restoring: a tab's order in the
    /// vector already came out of the file, so nothing here has to move
    /// anything — which is exactly why this must not be the way pinning
    /// happens at runtime. See [`TabStrip::toggle_pin`].
    pub(crate) fn restore_marks(
        &mut self,
        pinned: bool,
        color: Option<TabColor>,
        emoji: Option<TabEmoji>,
    ) {
        self.pinned = pinned;
        self.color = color;
        self.emoji = emoji;
    }

    /// When something last happened in any of its panes: the latest of
    /// their [`AgentSession::last_activity`], or `None` when nothing has
    /// happened in any of them.
    ///
    /// A tab's place in a list sorted by activity, and the time its row
    /// prints where one row stands for the whole tab.
    pub fn last_activity(&self) -> Option<SystemTime> {
        self.panes
            .iter()
            .filter_map(|pane| pane.session().last_activity)
            .max()
    }

    /// The panes it holds, in render order. Never empty.
    pub fn panes(&self) -> &PaneGroup {
        &self.panes
    }

    /// The panes, for splitting, closing and focusing them.
    ///
    /// Crate-private for the same reason as [`Pane::session_mut`]: everything
    /// here is drawn, so the way in from outside is `TabStrip::apply`.
    pub(crate) fn panes_mut(&mut self) -> &mut PaneGroup {
        &mut self.panes
    }

    /// What to print in the tab bar for the tab as a whole: the focused pane's
    /// title.
    ///
    /// This one line *is* `Tabs` granularity. Warp's row in that mode names
    /// the tab's focused pane and reads every field off it — title, status,
    /// working directory, branch, PR link, diff stats. A tab-level aggregate
    /// would be a different Warp feature (`VerticalTabsTabItemMode::Summary`,
    /// which is flagged off) rather than this one.
    pub fn title(&self) -> &str {
        self.panes.focused().map_or("", Pane::title)
    }

    /// Points the focused pane at `directory`, for a pane whose shell has not
    /// started yet.
    ///
    /// Only then, because a shell's directory is decided once, when it is
    /// started, from what its session says: Crook records where a shell goes
    /// and never drives it, so a directory written afterwards would relabel
    /// the row while the shell stayed where it was. `None` — the pane it was
    /// opened from had no readable directory — leaves the one a new session
    /// starts in.
    fn start_focused_pane_in(&mut self, directory: Option<PathBuf>) {
        let Some(directory) = directory else {
            return;
        };
        let pane = self.panes.focused_id();
        if let Some(pane) = self.panes.get_mut(pane) {
            pane.session_mut().working_directory = Some(directory);
        }
    }
}

/// Everything that can happen to the strip, from a click, a key or a menu.
///
/// The whole vocabulary, addressed by identity. `MoveLeft` and `MoveRight`
/// need no argument because there is only one tab a person can mean by them:
/// the one they are looking at.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum TabAction {
    /// Open a tab after the active one and select it.
    New,
    /// Open a tab in the same group as `tab`, making a group of the two when
    /// it has none, and select it.
    ///
    /// What a worktree opens into, and the whole reason groups exist. The
    /// checkout beside the one a person asked from belongs *with* it: same
    /// repository, one branch over. Splitting the tab said that by putting two
    /// agents in one rectangle, which is a different claim — that they are two
    /// halves of one screen — and it is the wrong one.
    ///
    /// Its shell starts where `tab`'s focused pane is working.
    NewInGroupOf(TabId),
    /// [`NewInGroupOf`](Self::NewInGroupOf) the tab `pane` is in, with the
    /// shell starting where `pane` is working rather than where that tab's
    /// focused pane is.
    ///
    /// The tab menu's "New group with tab", which is about the row that was
    /// pressed — and under `Panes` granularity that row need not be the pane
    /// its tab has focused.
    NewInGroupFrom(PaneId),
    /// Open a tab beside `tab` — at the end of its group, making a group of
    /// the two when `grouped` and it has none, and after its block otherwise —
    /// and leave the active tab as it is.
    ///
    /// What `crook tab new` opens. A tab an agent asked for is not one a
    /// person switched to: selecting it would move the keyboard out from
    /// under whoever is typing, and the rest of their line would land in the
    /// worker's field. It goes last in the most-recently-used order, since
    /// nobody has used it.
    NewBeside {
        /// The tab it opens beside.
        tab: TabId,
        /// Whether it joins that tab's group.
        grouped: bool,
    },
    /// Put a tab somewhere else in the list: into a group, out of one, or at
    /// another place among its neighbours.
    ///
    /// The one action a drop dispatches. `before` names the tab it lands in
    /// front of and `None` means last; `group` is the group it joins and
    /// `None` means none. The two are clamped against each other rather than
    /// trusted — see [`TabStrip::slot_for`] — so a target computed from a
    /// pointer position cannot break a group's contiguity however coarse the
    /// geometry that produced it.
    MoveTab {
        /// The tab being moved.
        tab: TabId,
        /// The group it lands in, or `None` to leave whatever group it is in.
        group: Option<GroupId>,
        /// The tab it lands in front of, or `None` for the end.
        before: Option<TabId>,
    },
    /// Move a whole group's block of tabs in front of `before`, or to the end.
    ///
    /// A block only ever lands between blocks: `before` is snapped to the
    /// start of whatever block holds it, because a group dropped into the
    /// middle of another group is the one arrangement the panel cannot draw.
    MoveGroup {
        /// The group being moved.
        group: GroupId,
        /// The tab whose block it lands in front of, or `None` for the end.
        before: Option<TabId>,
    },
    /// Fold a group's members away behind its heading, or show them again.
    ToggleGroup(GroupId),
    /// Close every tab of a group. When they are all of them, the window goes.
    CloseGroup(GroupId),
    /// Hold a tab at the front of its block, or let it go.
    ///
    /// Pinning *moves* it there and unpinning moves it to just past whatever
    /// is still pinned, so the list never has to be re-sorted and the boundary
    /// [`slot_for`](TabStrip::slot_for) clamps against stays where it says it
    /// is.
    TogglePin(TabId),
    /// Put a colour on a tab, or take it off.
    SetColor {
        /// The tab.
        tab: TabId,
        /// The colour, or `None` for the swatch with a line through it.
        color: Option<TabColor>,
    },
    /// Put a person's emoji on a tab, or take it off and let whatever drew
    /// the mark before draw it again.
    SetEmoji {
        /// The tab.
        tab: TabId,
        /// The emoji, or `None` for the automatic one.
        emoji: Option<TabEmoji>,
    },
    /// Close a tab, whether or not it is the active one.
    Close(TabId),
    /// Close every tab but this one, Chrome's "Close other tabs".
    ///
    /// Pinned tabs stay, as they do in Chrome: a pin is a person saying this
    /// one is not part of whatever is being cleared away. So do the members
    /// of a folded group, which are tabs like any other and go with the rest
    /// — see [`TabStrip::closed_by`].
    CloseOthers(TabId),
    /// Close every unpinned tab under this one in the panel. Chrome's "Close
    /// tabs to the right", which a vertical list puts below.
    CloseBelow(TabId),
    /// Close every unpinned tab above this one in the panel.
    CloseAbove(TabId),
    /// Make a tab the active one.
    Select(TabId),
    /// Move the active tab one slot towards the start.
    MoveLeft,
    /// Move the active tab one slot towards the end.
    MoveRight,
    /// Split the active tab's focused pane. Warp's
    /// `PaneGroupAction::Add(Direction)`.
    Split(Direction),
    /// Close one pane. When it is its tab's last pane the tab closes, and when
    /// that was the last tab the window does. Warp's `PaneGroupAction::Remove`
    /// → `Event::Exited` → `Workspace::close_tab`.
    ClosePane(PaneId),
    /// Focus a pane, activating its tab. Warp's
    /// `WorkspaceAction::FocusPane(PaneViewLocator)`.
    FocusPane(PaneId),
    /// Move the divider between two adjacent panes of the active tab.
    ///
    /// `leading` is the share of the pair that goes to the first of them, from
    /// zero to one. A ratio rather than pixels, because only the element that
    /// drew the two panes knows how wide they were — and only the group knows
    /// what a share means once other panes are beside them.
    ResizePanes {
        /// The pane on the left, or above.
        before: PaneId,
        /// The pane on the right, or below.
        after: PaneId,
        /// The share of the two of them that `before` takes.
        leading: f32,
    },
    /// Give every pane of the active tab an equal share again.
    EvenPanes,
    /// Move the divider beside the active tab's focused pane by one step.
    ///
    /// The keyboard's [`Self::ResizePanes`], and it names no pane for the
    /// reason [`Self::EvenPanes`] does not: a chord is pressed over the pane
    /// that has the keyboard, and which divider that means is the group's own
    /// question. See [`PaneGroup::nudge`].
    NudgePane {
        /// Give the focused pane more room, rather than less.
        grow: bool,
    },
    /// Give the active tab's focused pane the whole body, or the split back.
    ///
    /// tmux's `zoom-pane`, and it names no pane for the reason
    /// [`Self::EvenPanes`] does not. See [`PaneGroup::toggle_zoom`].
    ZoomPane,
}

/// What the shell must do after an action was applied.
///
/// The distinction between the first two variants is what keeps a held-down
/// shortcut off the GPU: an action can be perfectly legal and still change
/// nothing — moving the first tab further left, selecting the tab that is
/// already selected, closing a tab that a click closed a moment ago — and the
/// strip is the only thing that knows which. A caller that repainted on every
/// action would rebuild, lay out and paint the whole window at key-repeat rate
/// for a bar that did not move.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TabEffect {
    /// The action was a no-op. Nothing moved, so nothing needs redrawing.
    Unchanged,
    /// The strip changed and has to be drawn again.
    Changed,
    /// The last tab was closed. The strip refuses to empty itself, so the
    /// window goes instead — which is also what keeps every accessor here
    /// honest without a second invariant kept in a second file.
    CloseWindow,
}

/// The tabs of one window, in order, with one of them active.
///
/// The vector is private and the only way to change it is [`Self::apply`].
#[derive(Debug)]
pub struct TabStrip {
    tabs: Vec<Tab>,
    /// The groups any of those tabs belong to.
    ///
    /// Holds no membership and no order of its own — both are the tabs' — so
    /// there is nothing here to keep in step with the vector above. A group
    /// nobody is in is not a group: [`Self::prune`] drops it the moment its
    /// last member leaves, which is what stops an empty heading from
    /// outliving the work it named.
    groups: Vec<TabGroup>,
    /// The active tab's *identity*. Storing a position here is what forces
    /// every mutation to patch it; storing an identity means most mutations
    /// need no repair at all.
    active: TabId,
    /// Most-recently-used first, so closing the tab you are on returns you to
    /// the one you were on before rather than to whichever tab happens to sit
    /// to its right. Long-lived agent sessions make that the better answer;
    /// browsers pick the neighbour because their tabs are disposable.
    mru: Vec<TabId>,
    /// The order the tabs were in when the list was last a person's to
    /// arrange, while it is sorted by activity; `None` while it is theirs.
    ///
    /// Sorting moves the tabs themselves rather than only what the panel
    /// draws, so that the number a row leads with, the chord that selects by
    /// it, next and previous, and the session file all mean the order on
    /// screen without each being told of a second one. This is what that
    /// costs: the arrangement somebody dragged their tabs into, kept so that
    /// switching the sort off gives it back. See
    /// [`Self::sort_by_activity`] and [`Self::restore_arrangement`].
    arranged: Option<Vec<TabId>>,
    /// How many sessions this strip has ever opened, which is what the next
    /// one is named after — a tab's, or a pane's within a tab. Naming from
    /// `len()` instead repeats a name as soon as one in the middle is closed,
    /// and two agent sessions called "agent 3" are indistinguishable in the
    /// bar *and* in the body panel's heading. One counter for both, because in
    /// `Panes` view a pane and a tab are the same kind of row and a name that
    /// repeats across them is just as ambiguous.
    opened: u64,
}

impl Default for TabStrip {
    fn default() -> Self {
        Self::new()
    }
}

impl TabStrip {
    /// A strip with one tab in it, which is that tab's active.
    pub fn new() -> Self {
        let tab = Tab::new("agent 1");
        let id = tab.id();
        Self {
            tabs: vec![tab],
            groups: Vec::new(),
            active: id,
            mru: vec![id],
            arranged: None,
            opened: 1,
        }
    }

    /// An empty strip, for a caller that is about to fill it.
    ///
    /// **The one shape this type otherwise refuses to be in**, and it exists
    /// for exactly one caller: [`crate::session`], which builds a strip out of
    /// a file and cannot start from a strip that already has a tab nobody
    /// asked for. It is `pub(crate)` and paired with [`Self::adopt`]; a strip
    /// left empty draws no rows and answers `None` to everything, which is why
    /// the restoring path throws one away rather than opening a window with
    /// it.
    pub(crate) fn empty() -> Self {
        Self {
            tabs: Vec::new(),
            groups: Vec::new(),
            active: TabId::next(),
            mru: Vec::new(),
            arranged: None,
            opened: 0,
        }
    }

    /// Appends a tab built elsewhere, making it the active one.
    ///
    /// Nothing is settled yet: the restoring path adopts every tab before any
    /// group exists, and pins settled then treat the whole strip as one
    /// ungrouped run — a pinned tab in the second group was sorted to the
    /// very front, and its group gathered there after it. So the order is
    /// left exactly as the file wrote it, and [`Self::finish_restore`] settles
    /// it once, with every group in place.
    ///
    /// The counter moves with it, so the first tab a person opens after a
    /// restore is named after the ones that came back rather than repeating
    /// one of their names. Past every one of them, which is more than one a
    /// tab: each of its panes took a number when it was split off, and the
    /// numbers of tabs closed before the restore are gaps a count of what came
    /// back does not see. `agent 1` and `agent 3` back, with the second
    /// closed, went on to open another `agent 3`; one tab split in two came
    /// back as `agent 1` and `agent 2`, and the next tab was `agent 2`.
    pub(crate) fn adopt(&mut self, tab: Tab) {
        let id = tab.id();
        let highest = std::iter::once(tab.born_as.as_str())
            .chain(tab.panes().iter().map(|pane| pane.session().title.as_str()))
            .filter_map(|name| name.strip_prefix("agent ")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        self.opened = (self.opened + tab.panes().len() as u64).max(highest);
        self.tabs.push(tab);
        self.active = id;
        self.mru.insert(0, id);
    }

    /// Puts a closed tab back at `index`, into `group` when that group is
    /// still here, and selects it.
    ///
    /// What reopening a closed tab is: it goes back where it was, as near as
    /// the strip that is left allows, and it is the tab a person is looking at,
    /// since bringing it back is asking to look at it. As near as, because the
    /// strip has moved since, and put back at its raw index a tab closed out
    /// of the middle of a group sat between two of its members in none, while
    /// one closed beside a group made over its place since split that group in
    /// two. So it goes through [`Self::slot_for`] as a drop does: inside its
    /// group's run when the group is here, and between runs when it is not.
    pub(crate) fn reopen(&mut self, tab: Tab, index: usize, group: Option<GroupId>) -> TabEffect {
        let id = tab.id();
        self.adopt(tab);
        // Adopted onto the end, and lifted straight back off: the clamp
        // measures the strip it is going into, which is the strip without it.
        if let Some(mut tab) = self.tabs.pop() {
            tab.group = group.filter(|group| self.group(*group).is_some());
            let before = self.tabs.get(index).map(Tab::id);
            let at = self.slot_for(tab.group, before, tab.pinned);
            self.tabs.insert(at, tab);
        }
        self.repair(Some(id));
        TabEffect::Changed
    }

    /// Puts a closed group back over `tabs`, in their order, from `index`,
    /// and selects the one at `selected`. Answers the group, or `None` when
    /// there are no tabs to make one of.
    ///
    /// A new group, called `name` and folded or not as the closed one was: that
    /// one went with its last member, and a group's id is never reused — see
    /// [`GroupId`]. It lands between runs, as a moved group does, since one set
    /// down inside another group's run is the arrangement the panel cannot
    /// draw.
    pub(crate) fn reopen_group(
        &mut self,
        name: String,
        collapsed: bool,
        tabs: Vec<Tab>,
        index: usize,
        selected: usize,
    ) -> Option<GroupId> {
        let ids: Vec<TabId> = tabs.iter().map(Tab::id).collect();
        let first = *ids.first()?;
        let mut group = TabGroup::new(name);
        group.set_collapsed(collapsed);
        let id = group.id();
        self.groups.push(group);

        for tab in tabs {
            self.adopt(tab);
        }
        let moving = self.tabs.split_off(self.tabs.len() - ids.len());
        let at = self.slot_in_block(None, index.min(self.tabs.len()));
        for (offset, mut tab) in moving.into_iter().enumerate() {
            tab.group = Some(id);
            self.tabs.insert(at + offset, tab);
        }
        self.repair(Some(ids.get(selected).copied().unwrap_or(first)));
        Some(id)
    }

    /// Puts a closed pane back into `tab` where `place` says it was in the
    /// split, focused, and selects the tab. `Unchanged` for a tab that is not
    /// here. See [`PaneGroup::reopen`].
    pub(crate) fn reopen_pane(&mut self, tab: TabId, pane: Pane, place: &PanePlace) -> TabEffect {
        let Some(holder) = self.get_mut(tab) else {
            return TabEffect::Unchanged;
        };
        holder.panes_mut().reopen(pane, place);
        self.repair(Some(tab));
        TabEffect::Changed
    }

    /// Settles a strip [`Self::adopt`] and [`Self::adopt_group`] built, with
    /// `active` selected and the tabs in `used` in that order of use, most
    /// recent first.
    ///
    /// By identity rather than by position, like every other caller: gathering
    /// a group a hand-edited file scattered moves tabs, and a position counted
    /// before that names a different tab after it.
    ///
    /// Adopting leaves the order of use the reverse of the strip, which is no
    /// order anybody used the tabs in, and both closing the active tab and
    /// going back to the tab used before it read that order. So the file's
    /// order replaces it. A tab `used` does not name — one from a file written
    /// before the order was kept — goes after every tab it does, as adopted;
    /// and `active` goes first whatever `used` says, since the head of the
    /// order is the tab on screen.
    pub(crate) fn finish_restore(&mut self, active: TabId, used: &[TabId]) {
        let mut order = Vec::with_capacity(self.mru.len());
        for id in used.iter().chain(&self.mru) {
            if self.mru.contains(id) && !order.contains(id) {
                order.push(*id);
            }
        }
        self.mru = order;
        self.repair(Some(active));
    }

    /// How many tabs there are. Never zero.
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    /// Every tab, in bar order.
    pub fn iter(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter()
    }

    /// The tab with this id, if it is still open.
    pub fn get(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|tab| tab.id() == id)
    }

    /// The tab with this id, for reporting agent progress into it.
    ///
    /// Crate-private for the same reason as [`Pane::session_mut`].
    pub(crate) fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id() == id)
    }

    /// The active tab.
    ///
    /// `Option` rather than an `expect`: the strip really is never empty and
    /// [`Self::repair`] really does keep the active id resident, but an
    /// accessor that panics when they are both wrong is how Warp ended up with
    /// two of them, guarded by a special case in a different file behind a
    /// feature flag.
    pub fn active(&self) -> Option<&Tab> {
        self.get(self.active)
    }

    /// The active tab's id.
    pub fn active_id(&self) -> TabId {
        self.active
    }

    /// Whether a tab is the active one.
    pub fn is_active(&self, id: TabId) -> bool {
        self.active == id
    }

    /// Where a tab sits in bar order.
    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id() == id)
    }

    /// The tabs a close of several would take, in bar order: every tab of a
    /// group, or the unpinned tabs other than, under or above one tab.
    ///
    /// One answer for the three places that need it — the strip doing the
    /// close, the question asking before it, and "Reopen the closed tab"
    /// writing each one down — so none of them can disagree with the others
    /// about which tabs went. Empty for anything else, and for a tab or group
    /// that is not here.
    pub fn closed_by(&self, action: TabAction) -> Vec<TabId> {
        let (anchor, keep): (TabId, fn(usize, usize) -> bool) = match action {
            TabAction::Close(tab) => {
                return self.get(tab).map(Tab::id).into_iter().collect();
            }
            TabAction::CloseGroup(group) => return self.members(group).map(Tab::id).collect(),
            TabAction::CloseOthers(tab) => (tab, |at, anchor| at == anchor),
            TabAction::CloseBelow(tab) => (tab, |at, anchor| at <= anchor),
            TabAction::CloseAbove(tab) => (tab, |at, anchor| at >= anchor),
            _ => return Vec::new(),
        };
        let Some(anchor) = self.index_of(anchor) else {
            return Vec::new();
        };
        self.tabs
            .iter()
            .enumerate()
            .filter(|(at, tab)| !keep(*at, anchor) && !tab.is_pinned())
            .map(|(_, tab)| tab.id())
            .collect()
    }

    /// Tabs in most-recently-used order, active first.
    pub fn mru(&self) -> &[TabId] {
        &self.mru
    }

    /// The tab that was active before the active one, or `None` when there
    /// is no other tab.
    ///
    /// What "back to the tab I was on" goes to, and why pressing it twice
    /// comes home: selecting it puts it at the front of the list, and the tab
    /// it was asked from second. Found rather than read off the second slot,
    /// so the answer leans on nothing but the active tab's identity — the
    /// same reason the strip stores that rather than a position.
    pub fn used_before(&self) -> Option<TabId> {
        self.mru.iter().copied().find(|id| *id != self.active)
    }

    /// Every pane in the window, in bar order, with the tab holding it.
    pub fn panes(&self) -> impl Iterator<Item = (TabId, &Pane)> {
        self.tabs
            .iter()
            .flat_map(|tab| tab.panes().iter().map(|pane| (tab.id(), pane)))
    }

    /// The pane with this id, wherever it is.
    pub fn pane(&self, id: PaneId) -> Option<&Pane> {
        self.tabs.iter().find_map(|tab| tab.panes().get(id))
    }

    /// The pane with this id, for reporting agent progress into it.
    ///
    /// Crate-private for the same reason as [`Pane::session_mut`]. This is the
    /// agent-progress path now that a session belongs to a pane rather than to
    /// a tab.
    pub(crate) fn pane_mut(&mut self, id: PaneId) -> Option<&mut Pane> {
        self.tabs
            .iter_mut()
            .find_map(|tab| tab.panes_mut().get_mut(id))
    }

    /// The tab holding this pane, if it is still open.
    pub fn tab_of(&self, pane: PaneId) -> Option<TabId> {
        self.tabs
            .iter()
            .find(|tab| tab.panes().get(pane).is_some())
            .map(Tab::id)
    }

    /// Splits a new pane off `anchor` on `direction`'s side, starting where
    /// `anchor` is working, and leaves the focus and the active tab as they
    /// are: what `crook pane split` opens. See [`PaneGroup::split_beside`].
    ///
    /// Not a [`TabAction`]: no key, click or menu opens a pane nobody is
    /// moved to, and every action is one of those. `None` when `anchor` is
    /// not open.
    pub(crate) fn split_beside(&mut self, anchor: PaneId, direction: Direction) -> Option<PaneId> {
        let directory = self.pane_directory(anchor);
        let title = format!("agent {}", self.opened + 1);
        let tab = self.tab_holding_mut(anchor)?;
        let pane = tab.panes_mut().split_beside(anchor, direction, title)?;
        if let (Some(directory), Some(opened)) = (directory, tab.panes_mut().get_mut(pane)) {
            opened.session_mut().working_directory = Some(directory);
        }
        self.opened += 1;
        Some(pane)
    }

    /// The one pane a person is working in: the active tab's focused one.
    pub fn focused_pane_id(&self) -> Option<PaneId> {
        self.active().map(|tab| tab.panes().focused_id())
    }

    /// Where the focused pane's shell last said it was, for what opens from it.
    pub(crate) fn focused_directory(&self) -> Option<PathBuf> {
        self.directory_of(self.active)
    }

    /// Where a tab's focused pane's shell last said it was, for what opens
    /// from that tab.
    fn directory_of(&self, tab: TabId) -> Option<PathBuf> {
        self.pane_directory(self.get(tab)?.panes().focused_id())
    }

    /// Where a pane's shell last said it was, for what opens from it.
    fn pane_directory(&self, pane: PaneId) -> Option<PathBuf> {
        self.pane(pane)?.session().working_directory.clone()
    }

    /// Every row the bar should draw at this granularity, as the tab it
    /// belongs to and the pane it stands for.
    ///
    /// The direct port of Warp's `pane_ids_for_display_granularity`
    /// (`app/src/workspace/view/vertical_tabs.rs:6460`), lifted from one tab
    /// to the whole strip so the bar has a single thing to iterate. A row is a
    /// pane in both modes; what changes is how many of a tab's panes get one.
    pub fn rows(&self, granularity: Granularity) -> Vec<(TabId, PaneId)> {
        let mut rows = Vec::with_capacity(self.tabs.len());

        for tab in &self.tabs {
            let panes = tab.panes();
            match granularity {
                Granularity::Panes => {
                    rows.extend(panes.iter().map(|pane| (tab.id(), pane.id())));
                }
                // Warp falls back to the first pane, and so does this. It is
                // unreachable — `repair` keeps the focused id resident — but a
                // tab with no row at all would vanish from the bar with no way
                // left to click it back.
                Granularity::Tabs => {
                    let pane = panes.focused().or_else(|| panes.iter().next());
                    rows.extend(pane.map(|pane| (tab.id(), pane.id())));
                }
            }
        }

        rows
    }

    /// Every group with a tab in it.
    pub fn groups(&self) -> impl Iterator<Item = &TabGroup> {
        self.groups.iter()
    }

    /// The group with this id, if it still holds a tab.
    pub fn group(&self, id: GroupId) -> Option<&TabGroup> {
        self.groups.iter().find(|group| group.id() == id)
    }

    /// The tabs of a group, in strip order. Contiguous, always.
    pub fn members(&self, group: GroupId) -> impl Iterator<Item = &Tab> {
        self.tabs
            .iter()
            .filter(move |tab| tab.group() == Some(group))
    }

    /// The strip as the panel draws it: each group's members under the group,
    /// and every ungrouped tab on its own.
    ///
    /// This is the one place the contiguity invariant is *spent* rather than
    /// kept. Because members are contiguous, one walk in strip order produces
    /// the blocks in strip order with no sorting and no second pass — and a
    /// panel built from it cannot draw a tab twice or leave one out, whatever
    /// a drag did a frame ago.
    pub fn blocks(&self) -> Vec<Block> {
        let mut blocks: Vec<Block> = Vec::with_capacity(self.tabs.len());

        for tab in &self.tabs {
            match blocks.last_mut() {
                Some(block) if block.group.is_some() && block.group == tab.group() => {
                    block.tabs.push(tab.id());
                }
                _ => blocks.push(Block {
                    group: tab.group(),
                    tabs: vec![tab.id()],
                }),
            }
        }

        blocks
    }

    /// Renames a group.
    ///
    /// Crate-private and outside [`Self::apply`], for the reason
    /// [`Self::adopt`] is: an action is `Copy` and a name is a `String`. The
    /// vector is not touched, so nothing here can break the invariant `apply`
    /// exists to keep.
    pub(crate) fn rename_group(&mut self, id: GroupId, name: impl Into<String>) {
        if let Some(group) = self.groups.iter_mut().find(|group| group.id() == id) {
            group.set_name(name);
        }
    }

    /// Rebuilds a group a session file described, out of tabs already adopted.
    ///
    /// The restoring path's counterpart to [`Self::adopt`], and it has the
    /// same shape for the same reason: a file cannot be trusted to have
    /// written a group whose members were contiguous, so this gathers them
    /// rather than assuming them. A group naming no tab that came back is not
    /// created at all.
    pub(crate) fn adopt_group(&mut self, name: String, collapsed: bool, members: &[TabId]) {
        let members: Vec<TabId> = members
            .iter()
            .copied()
            .filter(|id| self.get(*id).is_some())
            .collect();
        let Some(&first) = members.first() else {
            return;
        };

        let mut group = TabGroup::new(name);
        group.set_collapsed(collapsed);
        let id = group.id();
        self.groups.push(group);

        for member in &members {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id() == *member) {
                tab.group = Some(id);
            }
        }

        // Gathered at the first member's place, so a hand-edited file that
        // scattered them cannot produce a strip the panel is unable to draw.
        let at = self.index_of(first).unwrap_or(self.tabs.len());
        let moving: Vec<Tab> = {
            let mut moving = Vec::with_capacity(members.len());
            let mut index = 0;
            while index < self.tabs.len() {
                if self.tabs[index].group() == Some(id) {
                    moving.push(self.tabs.remove(index));
                } else {
                    index += 1;
                }
            }
            moving
        };
        let at = at.min(self.tabs.len());
        for (offset, tab) in moving.into_iter().enumerate() {
            self.tabs.insert(at + offset, tab);
        }
        // Not settled here, for the reason `adopt` is not: a later group's
        // pinned tab would still be seen as ungrouped.
    }

    /// The half-open range of the vector a group's members occupy.
    ///
    /// `None` for a group with nothing in it, which is a group about to be
    /// pruned. Correct *because* members are contiguous: the first and last
    /// positions bound every member between them.
    fn run_of(&self, group: GroupId) -> Option<std::ops::Range<usize>> {
        let first = self
            .tabs
            .iter()
            .position(|tab| tab.group() == Some(group))?;
        let last = self
            .tabs
            .iter()
            .rposition(|tab| tab.group() == Some(group))?;
        Some(first..last + 1)
    }

    /// The half-open range of the vector the ungrouped run around `at`
    /// occupies.
    ///
    /// A block, for a tab that is in no group: the tabs either side of `at`
    /// that are in no group either, up to the first grouped one in each
    /// direction. This is what "first in its block" means where there is no
    /// group to be first in — and it is a *run* rather than "every ungrouped
    /// tab", because ungrouped tabs on the far side of a group are not
    /// somewhere a person would look for something they pinned here.
    fn ungrouped_run_around(&self, at: usize) -> std::ops::Range<usize> {
        let mut start = at.min(self.tabs.len());
        while start > 0 && self.tabs[start - 1].group().is_none() {
            start -= 1;
        }
        let mut end = at.min(self.tabs.len());
        while end < self.tabs.len() && self.tabs[end].group().is_none() {
            end += 1;
        }
        start..end
    }

    /// The block a slot belongs to: a group's run, or the ungrouped run.
    ///
    /// A group with no tabs in the strip — which is what a group is while its
    /// only member has been lifted out to be put back — is an empty block at
    /// `at`, and not the ungrouped run beside it. Asked about the neighbours
    /// instead, pinning the one tab left in a group put the group in front of
    /// the ungrouped tabs above it, which is the group moved rather than the
    /// tab brought to the front of its own block.
    fn block_around(&self, group: Option<GroupId>, at: usize) -> std::ops::Range<usize> {
        match group {
            Some(group) => self.run_of(group).unwrap_or(at..at),
            None => self.ungrouped_run_around(at),
        }
    }

    /// How many of a block's tabs are pinned.
    ///
    /// Sound as a *boundary* because the pinned ones are always at its front:
    /// every path that can change the order goes through
    /// [`slot_for`](Self::slot_for) or is refused by
    /// [`pins_first`](Self::pins_first), and two runs joined by what stood
    /// between them going are put in order by
    /// [`settle_pins`](Self::settle_pins).
    fn pinned_in(&self, block: &std::ops::Range<usize>) -> usize {
        self.tabs[block.clone()]
            .iter()
            .filter(|tab| tab.pinned)
            .count()
    }

    /// Puts the tabs in order of activity, the one with the latest news
    /// first, the way a chat list is ordered. Answers whether anything moved.
    ///
    /// What moves is a block: a group goes as one, at the place its most
    /// recent member earns, and its members are sorted the same way inside
    /// it — a group is a contiguous run that says several tabs are one piece
    /// of work, and news in one of them is news about the work. Pinned tabs
    /// stay where pinning put them: an ungrouped one ahead of everything
    /// else, a grouped one at the front of its group, and in the order they
    /// were in among themselves, which is the one order a drag still
    /// decides. A tab nothing has happened in goes after every tab something
    /// has, and tabs that tie keep the order they had.
    ///
    /// The first sort writes down the order it found, for
    /// [`Self::restore_arrangement`] to give back.
    pub fn sort_by_activity(&mut self) -> TabEffect {
        if self.arranged.is_none() {
            self.arranged = Some(self.tabs.iter().map(Tab::id).collect());
        }
        self.reorder(true, |tab| std::cmp::Reverse(tab.last_activity()))
    }

    /// Puts the tabs back in the order they were in before
    /// [`Self::sort_by_activity`] first moved them, as near as the strip that
    /// is left allows, and lets go of that order: the list is a person's to
    /// arrange again.
    ///
    /// As near as, because tabs have opened, closed and changed group since.
    /// A tab opened meanwhile was never arranged and goes after those that
    /// were, in the order it has now; a group goes where the first of its
    /// members was.
    pub fn restore_arrangement(&mut self) -> TabEffect {
        let Some(arranged) = self.arranged.take() else {
            return TabEffect::Unchanged;
        };
        let place = |tab: &Tab| {
            arranged
                .iter()
                .position(|id| *id == tab.id())
                .unwrap_or(usize::MAX)
        };
        self.reorder(false, place)
    }

    /// Where `tab` was in a person's own arrangement, while the list is
    /// sorted by activity and it had a place in one. What the session file
    /// keeps of [`Self::arranged`].
    pub fn arranged_place(&self, tab: TabId) -> Option<usize> {
        self.arranged.as_ref()?.iter().position(|id| *id == tab)
    }

    /// Takes the arrangement a session file kept: `order` is the tabs that
    /// had a place in it, in that order.
    ///
    /// The restoring path's counterpart to [`Self::sort_by_activity`]'s
    /// first call. The tabs came back in the sorted order the file wrote, and
    /// this is what lets switching the sort off after a restart still give
    /// back the order they were dragged into before it.
    pub(crate) fn adopt_arrangement(&mut self, order: Vec<TabId>) {
        self.arranged = Some(order);
    }

    /// Sorts the blocks by the least `key` among their tabs, and a group's
    /// members by their own, leaving ties as they were. Answers whether
    /// anything moved.
    ///
    /// With `pins_lead`, pins come before any key: an ungrouped pinned tab
    /// goes ahead of every other block, a group's pinned members ahead of
    /// its others, and a group is placed as an unpinned block whatever it
    /// holds, since a pin inside one holds a tab at the front of the group
    /// and not the group at the front of the list. Without it the key is the
    /// whole order, which is what putting an arrangement back wants: a tab
    /// pinned at the front of a run further down was there, and belongs
    /// there again. One walk over the blocks, so a group cannot be split by
    /// it, and [`Self::settle_pins`] after, for the runs the new order
    /// joined.
    fn reorder<K: Ord>(&mut self, pins_lead: bool, key: impl Fn(&Tab) -> K) -> TabEffect {
        let before: Vec<TabId> = self.tabs.iter().map(Tab::id).collect();

        let mut blocks: Vec<Vec<Tab>> = Vec::new();
        for tab in std::mem::take(&mut self.tabs) {
            match blocks.last_mut() {
                Some(block) if tab.group.is_some() && block[0].group == tab.group => {
                    block.push(tab);
                }
                _ => blocks.push(vec![tab]),
            }
        }
        // A tab the pins hold has no key at all, which is what keeps the
        // pinned in the order they were in among themselves: `None` is less
        // than any key, and the sort is stable.
        let held = |tab: &Tab| pins_lead && tab.pinned;
        for block in &mut blocks {
            block.sort_by_key(|tab| (!held(tab)).then(|| key(tab)));
        }
        // A block is never empty: each was made around a tab.
        blocks.sort_by_key(|block| {
            let leads = block[0].group.is_none() && held(&block[0]);
            (!leads).then(|| block.iter().map(&key).min())
        });
        self.tabs = blocks.into_iter().flatten().collect();
        self.settle_pins();

        if self.tabs.iter().map(Tab::id).eq(before) {
            TabEffect::Unchanged
        } else {
            TabEffect::Changed
        }
    }

    /// Puts every block's pinned tabs back in front of its unpinned ones,
    /// keeping the order inside each half.
    ///
    /// The one case the clamps cannot see coming: a block that goes from
    /// between two ungrouped runs — a group closed, moved away, or emptied by
    /// its last member leaving — joins them into one, and each brought its
    /// own pins at its own front. `[a*, b, (group), d*, e]` became
    /// `[a*, b, d*, e]`, a pinned tab under an unpinned one, and then every
    /// move [`pins_first`](Self::pins_first) checks was refused inside that
    /// run and [`pinned_in`](Self::pinned_in) counted a boundary that was not
    /// there. Sorted here, where every change to the order ends, it is
    /// `[a*, d*, b, e]`: both still pinned, both at the front of the one run
    /// they are now in. A strip already in order is left exactly as it is.
    fn settle_pins(&mut self) {
        let mut start = 0;
        while start < self.tabs.len() {
            let block = self.block_around(self.tabs[start].group(), start);
            if !self.pins_first(&block) {
                // Stable, so each half keeps the order it had.
                self.tabs[block.clone()].sort_by_key(|tab| !tab.pinned);
            }
            start = block.end.max(start + 1);
        }
    }

    /// Whether a block's pinned tabs are all in front of its unpinned ones.
    fn pins_first(&self, block: &std::ops::Range<usize>) -> bool {
        self.tabs[block.clone()]
            .iter()
            .skip_while(|tab| tab.pinned)
            .all(|tab| !tab.pinned)
    }

    /// Where a tab joining `group` in front of `before` actually goes.
    ///
    /// The clamp the drop targets are trusted through. A pointer between two
    /// rows says two things that can disagree — which gap it is in, and which
    /// group's band it is over — and the honest resolution is to believe the
    /// group and move the gap, because the group is what the person is aiming
    /// at and the gap is only how far their hand got. So:
    ///
    /// * joining a group, the slot is pulled into that group's run;
    /// * joining none, a slot *inside* somebody's run is pushed out to its
    ///   nearer end, rather than splitting them.
    ///
    /// Either way the result is a position no group's contiguity survives by
    /// luck.
    fn slot_for(&self, group: Option<GroupId>, before: Option<TabId>, pinned: bool) -> usize {
        let raw = before
            .and_then(|id| self.index_of(id))
            .unwrap_or(self.tabs.len());

        let at = self.slot_in_block(group, raw);

        // And then the second clamp, which is pinning's whole enforcement:
        // inside the block this landed in, the pinned tabs are at the front
        // and an unpinned one may not get in among them. A drop is a pointer
        // position, and a pointer that stopped halfway up a block of pinned
        // rows is not somebody asking to unpin anything.
        let block = self.block_around(group, at);
        let boundary = block.start + self.pinned_in(&block);
        if pinned {
            at.min(boundary)
        } else {
            at.max(boundary)
        }
    }

    /// The first clamp: into the run its group owns, or out of somebody
    /// else's.
    fn slot_in_block(&self, group: Option<GroupId>, raw: usize) -> usize {
        match group {
            // Into a group that still has members: inside its run, wherever
            // in it the pointer got to. A group whose only member is the tab
            // being moved has no run left, which puts the tab where a tab
            // joining no group is: anywhere but between two members of
            // somebody else's. The raw slot, taken as it was, could be there,
            // and the group split around it drew as two.
            Some(group) => match self.run_of(group) {
                Some(run) => raw.clamp(run.start, run.end),
                None => self.slot_in_block(None, raw),
            },
            // Into no group: never between two members of one. The nearer end
            // wins, so a drop just past a group's first member lands above the
            // group rather than teleporting to the bottom of it.
            None => match self.tabs.get(raw).and_then(Tab::group) {
                Some(landed_in) => match self.run_of(landed_in) {
                    Some(run) if raw > run.start => {
                        if raw - run.start <= run.end - raw {
                            run.start
                        } else {
                            run.end
                        }
                    }
                    _ => raw,
                },
                None => raw,
            },
        }
    }

    /// Pins a tab to the front of its block, or lets it go.
    ///
    /// The flag and the move are one step, because they are one fact: a tab
    /// that said it was pinned and sat in the middle of its block would be a
    /// list whose order disagrees with its own rows, and the boundary
    /// [`slot_for`](Self::slot_for) clamps against would be a guess.
    ///
    /// Pinning lands it *after* whatever is already pinned rather than at the
    /// very front, and unpinning lands it *first* among the unpinned. Both are
    /// the shortest move that satisfies the rule, which is what keeps the rest
    /// of a person's order where they put it.
    fn toggle_pin(&mut self, id: TabId) -> TabEffect {
        let Some(from) = self.index_of(id) else {
            return TabEffect::Unchanged;
        };
        let group = self.tabs[from].group();

        let mut moving = self.tabs.remove(from);
        moving.pinned = !moving.pinned;

        let block = self.block_around(group, from);
        let at = block.start + self.pinned_in(&block);
        self.tabs.insert(at, moving);
        TabEffect::Changed
    }

    /// Moves one tab, joining `group` and landing in front of `before`.
    fn move_tab(&mut self, tab: TabId, group: Option<GroupId>, before: Option<TabId>) -> TabEffect {
        let Some(from) = self.index_of(tab) else {
            return TabEffect::Unchanged;
        };
        // A group that has been pruned since the frame the drag started on is
        // not a group to join. Naming no group is always legal.
        if group.is_some_and(|id| self.group(id).is_none()) {
            return TabEffect::Unchanged;
        }
        let left = self.tabs[from].group();
        if before == Some(tab) {
            // "In front of itself" is where it already is.
            return TabEffect::Unchanged;
        }

        let mut moving = self.tabs.remove(from);
        moving.group = group;
        let at = self.slot_for(group, before, moving.pinned);
        let unchanged = at == from && left == group;
        self.tabs.insert(at, moving);

        if unchanged {
            return TabEffect::Unchanged;
        }
        if let Some(left) = left.filter(|left| Some(*left) != group) {
            self.prune(left);
        }
        self.repair(None);
        TabEffect::Changed
    }

    /// Moves a whole group's block in front of `before`'s block.
    fn move_group(&mut self, group: GroupId, before: Option<TabId>) -> TabEffect {
        let Some(run) = self.run_of(group) else {
            return TabEffect::Unchanged;
        };
        // A block dropped on itself has not moved, and a block dropped on one
        // of its own members would be asked to land inside itself.
        if before.is_some_and(|id| self.tabs[run.clone()].iter().any(|tab| tab.id() == id)) {
            return TabEffect::Unchanged;
        }

        // Snapped to the start of whatever block holds `before`: a group only
        // ever lands between blocks.
        let at = match before.and_then(|id| self.index_of(id)) {
            Some(index) => match self.tabs[index].group().and_then(|id| self.run_of(id)) {
                Some(landed_in) => landed_in.start,
                None => index,
            },
            None => self.tabs.len(),
        };
        // Both ends of its own run are where it already is: dropping a block
        // just above itself and dropping it just below itself are the same
        // arrangement, and reporting either as a change repaints the window
        // for nothing.
        if at == run.start || at == run.end {
            return TabEffect::Unchanged;
        }

        let moving: Vec<Tab> = self.tabs.drain(run.clone()).collect();
        // Everything after the run has shifted left by its length.
        let at = if at > run.start {
            at - moving.len()
        } else {
            at
        };
        for (offset, tab) in moving.into_iter().enumerate() {
            self.tabs.insert(at + offset, tab);
        }
        self.repair(None);
        TabEffect::Changed
    }

    /// Where a tab opened after the tab at `index` goes.
    ///
    /// Past the rest of that tab's group when it is in one, because a tab
    /// that belongs to nothing cannot be dropped into the middle of tabs that
    /// belong together — Warp's `clamp_to_unpinned_region` is the same move
    /// for its own reason — and at the end when there is no such tab.
    fn slot_after(&self, index: Option<usize>) -> usize {
        let at = match index {
            Some(index) => match self.tabs[index].group().and_then(|id| self.run_of(id)) {
                Some(run) => run.end,
                None => index + 1,
            },
            None => self.tabs.len(),
        };
        // And through the clamp every other move goes through, so that
        // opening a tab from a pinned one puts it after the pins rather than
        // among them.
        self.slot_for(None, self.tabs.get(at).map(Tab::id), false)
    }

    /// Opens a tab at the end of `anchor`'s group, making one of the two when
    /// it has none, with its shell starting in `directory`, and selects it
    /// when `select` says to.
    fn new_in_group_of(
        &mut self,
        anchor: TabId,
        directory: Option<PathBuf>,
        select: bool,
    ) -> TabEffect {
        let Some(index) = self.index_of(anchor) else {
            return TabEffect::Unchanged;
        };

        let group = match self.tabs[index].group() {
            Some(group) => group,
            None => {
                // Named after the tab it was made around, which is the only
                // name there is at this point and a better one than "New
                // Group": the heading says which piece of work the checkouts
                // under it belong to. Its *displayed* title, so a tab whose
                // agent has named its own work lends the group that name
                // rather than the "agent 3" nobody chose. A caller that knows
                // the repository renames it — see [`Self::rename_group`].
                let anchor = &self.tabs[index];
                let name = match anchor.title() {
                    "" => anchor.name().to_owned(),
                    title => title.to_owned(),
                };
                let group = TabGroup::new(name);
                let id = group.id();
                self.groups.push(group);
                self.tabs[index].group = Some(id);
                id
            }
        };

        self.opened += 1;
        let mut tab = Tab::new(format!("agent {}", self.opened));
        tab.group = Some(group);
        // Where it was opened from is working, for the reason `New` gives:
        // the anchor's focused pane, or the row the tab menu's "New group
        // with tab" was right-clicked on — and neither need be in the tab
        // with the keyboard. A worktree writes its own checkout over this,
        // and `crook tab new` the directory of the pane that asked when it
        // has one.
        tab.start_focused_pane_in(directory);
        let id = tab.id();
        // After the group's last member. A worktree is the newest thing in the
        // group, and the alternative — beside the tab it was asked from — puts
        // it in the middle of checkouts made before it.
        let at = self.run_of(group).map_or(index + 1, |run| run.end);
        self.tabs.insert(at, tab);
        if select {
            self.repair(Some(id));
        } else {
            // Last in the order of use, for the reason `NewBeside` gives.
            self.mru.push(id);
            self.repair(None);
        }
        TabEffect::Changed
    }

    /// Closes every tab of a group.
    fn close_group(&mut self, group: GroupId) -> TabEffect {
        let members: Vec<TabId> = self.members(group).map(Tab::id).collect();
        if members.is_empty() {
            return TabEffect::Unchanged;
        }
        // Closing every tab there is closes the window, and it says so once
        // rather than closing tabs until `close` refuses and leaves a group
        // half gone.
        if members.len() >= self.tabs.len() {
            return TabEffect::CloseWindow;
        }

        for member in members {
            self.close(member);
        }
        TabEffect::Changed
    }

    /// The group a tab hopped into `to` lands in: the one *both* of its new
    /// neighbours are in, and otherwise none.
    ///
    /// Called with the tab already lifted out of the vector, so `to` is a gap
    /// between two tabs that are staying put. Landing between two members of
    /// one group is the only way into a group and the only way to stay in one;
    /// every other gap is outside every group, which is exactly the reading
    /// that keeps a run unbroken.
    fn neighbouring_group(&self, to: usize) -> Option<GroupId> {
        let before = to
            .checked_sub(1)
            .and_then(|index| self.tabs.get(index))
            .and_then(Tab::group);
        let after = self.tabs.get(to).and_then(Tab::group);
        (before == after).then_some(before).flatten()
    }

    /// Drops a group nobody is in any more.
    fn prune(&mut self, group: GroupId) {
        if self.members(group).next().is_none() {
            self.groups.retain(|held| held.id() != group);
        }
    }

    /// Applies an action. The only way the strip changes.
    pub fn apply(&mut self, action: TabAction) -> TabEffect {
        match action {
            TabAction::New => {
                self.opened += 1;
                let mut tab = Tab::new(format!("agent {}", self.opened));
                let id = tab.id();
                // Where the person is working, not where Crook was started:
                // from the Dock that is `/`, read as the home directory, and a
                // new tab that always opened in `~` sent them `cd`-ing back to
                // the directory they had just been in. A directory gone since
                // is the pty's to fall back from, as it is for a restored one.
                tab.start_focused_pane_in(self.focused_directory());
                // After the active tab, which is where a person who just
                // branched off what they were doing expects to find it.
                let at = self.slot_after(self.index_of(self.active));
                self.tabs.insert(at, tab);
                self.repair(Some(id));
                TabEffect::Changed
            }

            TabAction::NewInGroupOf(anchor) => {
                self.new_in_group_of(anchor, self.directory_of(anchor), true)
            }

            TabAction::NewInGroupFrom(pane) => {
                let Some(anchor) = self.tab_of(pane) else {
                    return TabEffect::Unchanged;
                };
                self.new_in_group_of(anchor, self.pane_directory(pane), true)
            }

            TabAction::NewBeside { tab, grouped: true } => {
                self.new_in_group_of(tab, self.directory_of(tab), false)
            }

            TabAction::NewBeside {
                tab: anchor,
                grouped: false,
            } => {
                let Some(index) = self.index_of(anchor) else {
                    return TabEffect::Unchanged;
                };
                self.opened += 1;
                let mut tab = Tab::new(format!("agent {}", self.opened));
                // Where the tab it opens beside is working, as it would be in
                // that tab's group. `crook tab new`, the one caller, writes the
                // asking pane's own directory over this when it has one.
                tab.start_focused_pane_in(self.directory_of(anchor));
                let id = tab.id();
                let at = self.slot_after(Some(index));
                self.tabs.insert(at, tab);
                self.mru.push(id);
                self.repair(None);
                TabEffect::Changed
            }

            TabAction::MoveTab { tab, group, before } => self.move_tab(tab, group, before),

            TabAction::MoveGroup { group, before } => self.move_group(group, before),

            TabAction::ToggleGroup(id) => {
                let Some(group) = self.groups.iter_mut().find(|group| group.id() == id) else {
                    return TabEffect::Unchanged;
                };
                let collapsed = group.is_collapsed();
                group.set_collapsed(!collapsed);
                TabEffect::Changed
            }

            TabAction::CloseGroup(group) => self.close_group(group),

            TabAction::TogglePin(id) => self.toggle_pin(id),

            TabAction::SetColor { tab, color } => match self.get_mut(tab) {
                Some(tab) if tab.color != color => {
                    tab.color = color;
                    TabEffect::Changed
                }
                _ => TabEffect::Unchanged,
            },

            TabAction::SetEmoji { tab, emoji } => match self.get_mut(tab) {
                Some(tab) if tab.emoji != emoji => {
                    tab.emoji = emoji;
                    TabEffect::Changed
                }
                _ => TabEffect::Unchanged,
            },

            TabAction::Close(id) => self.close(id),

            TabAction::CloseOthers(_) | TabAction::CloseBelow(_) | TabAction::CloseAbove(_) => {
                let doomed = self.closed_by(action);
                if doomed.is_empty() {
                    return TabEffect::Unchanged;
                }
                // Never every tab, since the one it was asked about stays,
                // so `close` never has to refuse halfway through.
                for tab in doomed {
                    self.close(tab);
                }
                TabEffect::Changed
            }

            TabAction::Select(id) => self.select(id),

            TabAction::MoveLeft => self.hop(-1),
            TabAction::MoveRight => self.hop(1),

            TabAction::Split(direction) => {
                // A split opens an agent session, so it is named out of the
                // same counter a new tab is, and the counter only advances
                // once there is a pane wearing the name.
                let title = format!("agent {}", self.opened + 1);
                // Where the pane being split is working, for the reason `New`
                // gives: a split is the other way to open a shell beside the
                // one a person is in. Read first, since the split moves the
                // focus onto the pane it makes.
                let directory = self.focused_directory();
                let active = self.active;
                let Some(tab) = self.get_mut(active) else {
                    // Unreachable: `repair` keeps the active id resident.
                    return TabEffect::Unchanged;
                };

                tab.panes_mut().split(direction, title);
                tab.start_focused_pane_in(directory);
                self.opened += 1;
                TabEffect::Changed
            }

            TabAction::ClosePane(id) => {
                let Some(tab) = self.tab_holding_mut(id) else {
                    return TabEffect::Unchanged;
                };
                let tab_id = tab.id();

                match tab.panes_mut().close(id) {
                    PaneEffect::Unchanged => TabEffect::Unchanged,
                    PaneEffect::Changed => TabEffect::Changed,
                    // The group refuses to empty itself exactly as the strip
                    // does, so closing a tab's last pane is closing the tab —
                    // and `close` is still the only place that knows the last
                    // tab takes the window with it.
                    PaneEffect::GroupEmptied => self.close(tab_id),
                }
            }

            TabAction::FocusPane(id) => {
                let Some(tab) = self.tab_holding_mut(id) else {
                    return TabEffect::Unchanged;
                };
                let tab_id = tab.id();

                // The pane first, its tab second. Warp's ordering, and its
                // comment says why (`app/src/workspace/view.rs:5878`):
                // activating the tab first re-focuses whichever pane already
                // held input focus, and the pane that was asked for loses it
                // again. Crook's panes hold no input focus yet, so the wrong
                // order would look right today and break the day they do.
                let focused = tab.panes_mut().focus(id);
                let selected = self.select(tab_id);

                if focused == PaneEffect::Changed || selected == TabEffect::Changed {
                    TabEffect::Changed
                } else {
                    TabEffect::Unchanged
                }
            }

            // Both of these are about the *active* tab's split, because a
            // divider is a thing on screen and only the active tab has any.
            TabAction::ResizePanes {
                before,
                after,
                leading,
            } => match self.get_mut(self.active) {
                Some(tab) => pane_effect(tab.panes_mut().resize(before, after, leading)),
                None => TabEffect::Unchanged,
            },

            TabAction::NudgePane { grow } => match self.get_mut(self.active) {
                Some(tab) => pane_effect(tab.panes_mut().nudge(grow)),
                None => TabEffect::Unchanged,
            },

            TabAction::EvenPanes => match self.get_mut(self.active) {
                Some(tab) => pane_effect(tab.panes_mut().even_out()),
                None => TabEffect::Unchanged,
            },

            TabAction::ZoomPane => match self.get_mut(self.active) {
                Some(tab) => pane_effect(tab.panes_mut().toggle_zoom()),
                None => TabEffect::Unchanged,
            },
        }
    }

    fn select(&mut self, id: TabId) -> TabEffect {
        if self.active == id || self.get(id).is_none() {
            return TabEffect::Unchanged;
        }
        self.repair(Some(id));
        TabEffect::Changed
    }

    fn tab_holding_mut(&mut self, pane: PaneId) -> Option<&mut Tab> {
        self.tabs
            .iter_mut()
            .find(|tab| tab.panes().get(pane).is_some())
    }

    fn close(&mut self, id: TabId) -> TabEffect {
        let Some(index) = self.index_of(id) else {
            return TabEffect::Unchanged;
        };

        // The strip is non-empty by construction, and this is the whole of it:
        // the last tab is never removed, the window is closed instead.
        if self.tabs.len() == 1 {
            return TabEffect::CloseWindow;
        }

        let closed = self.tabs.remove(index);
        // A heading with nothing under it is not a group. Pruned here rather
        // than by whoever called `close`, because this is the one place a tab
        // ever leaves the vector.
        if let Some(group) = closed.group() {
            self.prune(group);
        }
        // `repair` prefers whoever is at the front of the MRU list once the
        // closed tab is gone, so closing the active tab needs no successor
        // computed here and closing any other tab needs nothing at all.
        self.repair(None);
        TabEffect::Changed
    }

    fn hop(&mut self, offset: isize) -> TabEffect {
        let Some(from) = self.index_of(self.active) else {
            return TabEffect::Unchanged;
        };
        let Some(to) = from
            .checked_add_signed(offset)
            .filter(|to| *to < self.len())
        else {
            // Already at the end it was asked to move towards.
            return TabEffect::Unchanged;
        };

        // Remove-and-insert rather than swap, so the same code moves a tab one
        // slot or ten. Nothing needs repairing afterwards, because `active`
        // names the tab that just moved rather than the slot it was in.
        let mut tab = self.tabs.remove(from);
        // A tab hopped past the end of its group leaves it, and one hopped
        // into somebody else's joins theirs. That is what the keyboard has to
        // mean once there are groups: the alternative is a shortcut that can
        // put a tab between two members of a group it is not in, which is the
        // one arrangement the panel cannot draw.
        let left = tab.group();
        tab.group = self.neighbouring_group(to);
        let joined = tab.group();
        self.tabs.insert(to, tab);
        // A hop does not unpin anything, so one that would put an unpinned
        // tab above a pinned one — or a pinned one below — goes nowhere,
        // the way a hop at the end of the strip does.
        if !self.pins_first(&self.block_around(joined, to)) {
            let mut tab = self.tabs.remove(to);
            tab.group = left;
            self.tabs.insert(from, tab);
            return TabEffect::Unchanged;
        }
        if let Some(left) = left.filter(|left| Some(*left) != joined) {
            self.prune(left);
        }
        self.repair(None);
        TabEffect::Changed
    }

    /// The single place `active` is ever assigned, and the single place the
    /// MRU list is pruned.
    ///
    /// It picks by identity, in order of preference: the tab the caller asked
    /// for, the tab that was already active, the most recently used survivor,
    /// and finally the first tab. No branch of it knows what a removal or a
    /// reorder did to anyone's position, which is exactly why none of them can
    /// get it wrong.
    fn repair(&mut self, preferred: Option<TabId>) {
        self.settle_pins();

        let open: Vec<TabId> = self.tabs.iter().map(Tab::id).collect();
        self.mru.retain(|id| open.contains(id));

        let Some(chosen) = preferred
            .filter(|id| self.get(*id).is_some())
            .or_else(|| self.get(self.active).map(Tab::id))
            .or_else(|| self.mru.first().copied())
            .or_else(|| self.tabs.first().map(Tab::id))
        else {
            debug_assert!(false, "the strip emptied itself, which `close` forbids");
            return;
        };

        self.active = chosen;
        self.mru.retain(|id| *id != chosen);
        self.mru.insert(0, chosen);
    }
}

/// One run of the strip the panel draws as a unit: a group with its members,
/// or a single tab that is in no group.
///
/// Warp's `render_groups` builds the same thing inline and calls the halves
/// `grouped` and `ungrouped`; naming it makes the panel's loop one `match`
/// instead of a state machine, and makes "the blocks are in strip order" a
/// thing [`TabStrip::blocks`] can be tested for without a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The group these tabs belong to, or `None` for a lone ungrouped tab.
    pub group: Option<GroupId>,
    /// Its tabs, in strip order. Never empty; exactly one when `group` is
    /// `None`.
    pub tabs: Vec<TabId>,
}

/// What a change inside one tab's panes means to the strip.
///
/// Only for the changes that cannot empty a group. `GroupEmptied` is the
/// closing path's, where it means "and then the tab goes", and it is handled
/// there rather than mapped here — a resize that reported it would be a bug,
/// and reading it as `Unchanged` is the answer that changes nothing.
fn pane_effect(effect: PaneEffect) -> TabEffect {
    match effect {
        PaneEffect::Changed => TabEffect::Changed,
        PaneEffect::Unchanged | PaneEffect::GroupEmptied => TabEffect::Unchanged,
    }
}

#[cfg(test)]
mod starting_directory_tests {
    use super::*;

    /// The bug: a macOS app opened from the Dock is launched by LaunchServices
    /// with `/` as its working directory, so every tab recorded the root of
    /// the disk and said so for the rest of its life.
    #[test]
    fn the_root_of_the_disk_is_not_where_anybody_works() {
        assert_eq!(
            resolve_starting_directory(
                Some(PathBuf::from("/")),
                Some(PathBuf::from("/Users/eugen")),
                false,
            ),
            Some(PathBuf::from("/Users/eugen")),
        );
    }

    /// Unless somebody said so: `crook --working-directory /`, which is what
    /// a file manager's "Open terminal here" runs on the root of the disk.
    #[test]
    fn the_root_of_the_disk_is_where_a_named_directory_starts() {
        assert_eq!(
            resolve_starting_directory(
                Some(PathBuf::from("/")),
                Some(PathBuf::from("/Users/eugen")),
                true,
            ),
            Some(PathBuf::from("/")),
        );
    }

    /// Started from a shell, which is every launch that is not the Dock: a new
    /// tab opens where the last one was, and this must not touch that.
    #[test]
    fn a_real_directory_is_left_alone() {
        let here = PathBuf::from("/Users/eugen/work/connectly-frontend");
        for named in [false, true] {
            assert_eq!(
                resolve_starting_directory(
                    Some(here.clone()),
                    Some(PathBuf::from("/Users/eugen")),
                    named,
                ),
                Some(here.clone()),
            );
        }
    }

    /// A machine with no readable home is not a reason to have no directory at
    /// all; the root is still better than nothing to start a shell in.
    #[test]
    fn the_root_survives_when_there_is_no_home() {
        assert_eq!(
            resolve_starting_directory(Some(PathBuf::from("/")), None, false),
            Some(PathBuf::from("/")),
        );
        assert_eq!(resolve_starting_directory(None, None, false), None);
    }

    /// What `--working-directory` does, as `open_window` calls it: the move,
    /// and the word that the root it moved to was meant. Into the directory
    /// the tests already run in, because the working directory is the whole
    /// test binary's; and the only test that calls it, so the flag is read
    /// before anything else could have set it.
    #[test]
    fn a_named_directory_is_moved_into_and_remembered_as_named() {
        let here = std::env::current_dir().expect("the tests run somewhere");

        assert!(start_in(&here.join("not a directory anybody made")).is_err());
        assert!(
            !DIRECTORY_WAS_NAMED.load(Ordering::Relaxed),
            "a move that failed said Crook was where it was sent"
        );

        start_in(&here).expect("the directory the tests run in");
        assert_eq!(std::env::current_dir().ok(), Some(here));
        assert!(DIRECTORY_WAS_NAMED.load(Ordering::Relaxed));
    }
}

#[cfg(test)]
mod naming_tests {
    use super::*;

    fn session() -> AgentSession {
        AgentSession::new("agent 3")
    }

    /// The order a person would answer "what is that tab?" in.
    #[test]
    fn a_name_is_whatever_says_the_most_about_the_work() {
        let mut s = session();
        assert_eq!(s.name(), None, "a fresh shell has nothing to say yet");

        s.running_command = Some("cargo test".to_owned());
        assert_eq!(s.name(), Some("cargo test"), "what it is running");

        s.derived_title = Some("AG-2517 UI simplify".to_owned());
        assert_eq!(
            s.name(),
            Some("AG-2517 UI simplify"),
            "what the agent calls its work outranks the command running it"
        );

        s.custom_title = Some("the flaky one".to_owned());
        assert_eq!(
            s.name(),
            Some("the flaky one"),
            "and a person outranks everything"
        );
    }

    /// The bug this replaces: `opened` only ever counts up, so the numbers are
    /// birth order rather than position — close a few tabs and `agent 7` sits
    /// beside `agent 23`, naming nothing and ordering nothing.
    #[test]
    fn the_placeholder_is_the_last_resort_and_not_the_first() {
        let mut s = session();
        assert_eq!(
            s.display_title(),
            "agent 3",
            "with nothing at all to say, the placeholder is still better than \
             an empty row"
        );
        s.running_command = Some("claude".to_owned());
        assert_eq!(s.display_title(), "claude");
    }

    /// A tab goes back to being about its directory when the command stops,
    /// rather than keeping the name of the last thing that happened to run.
    #[test]
    fn a_finished_command_stops_naming_the_tab() {
        let mut s = session();
        s.running_command = Some("cargo test".to_owned());
        assert_eq!(s.name(), Some("cargo test"));
        s.running_command = None;
        assert_eq!(s.name(), None, "the row puts the directory here instead");
    }
}
