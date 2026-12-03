//! What a row says, and the small pieces it is drawn out of.
//!
//! One shape now — the panel's — and this file is what is left of the day
//! there were two: a row is described here and laid out there, which is why
//! the description survived the strip that used to share it.
//! They differ in how many lines they have room for and in what wraps them,
//! and they must not differ in *which fact goes on which line* — that is
//! Warp's table, it is what the "Pane title as" menu section writes, and two
//! copies of it would disagree the first time one was edited.
//!
//! So the table lives here once, as [`RowFacts`]: resolve a session and its
//! git facts into three strings, then ask for the title, the description, the
//! metadata or the subtitle. Warp's comment at `vertical_tabs.rs:4396`:
//!
//! ```text
//! | Pane title as    | line 1               | line 2 (description) | line 3 left       |
//! | Command          | command/conversation | working directory    | git branch        |
//! | WorkingDirectory | working directory    | command/conversation | git branch        |
//! | Branch           | git branch           | command/conversation | working directory |
//! ```
//!
//! The strip has room for two lines and takes line 1 and line 3's left text;
//! the panel has room for three in `Expanded` and takes all of them. Neither
//! decides what those lines *are*.
//!
//! One thing overrides the table: an agent that has stopped to ask, and
//! said what for. While it is waiting, line 2 — the `Expanded` description
//! and the `Compact` subtitle — is the question rather than the directory or
//! the branch, because "wants to run `rm -rf build`" is what decides whether
//! a person comes now, and which branch the pane is on is not. An agent that
//! failed and said how has stopped too, and "You've hit your limit" takes
//! the line for the same reason. The moment the agent goes back to work the
//! message goes with it (see `AgentSession::message`), and the line says
//! what the table says again.
//! A notification a program sent while nobody was looking takes the same
//! line for as long as nobody has — see `AgentSession::row_message`.
//! And while the agent's permission hook is waiting on a question the
//! window holds, the line is that question — "Bash: rm -rf build", read off
//! what the hook handed the window rather than anything the agent said —
//! for as long as the pane needs input. Only a question the window could
//! answer: one it cannot, from a process it cannot place, never speaks for
//! the agent on its row. See [`RowFacts::asking`].
//!
//! When none of those has the line, a row nobody is looking at says the two
//! things a chat list says under a name — see [`RowFacts::preview`]. What
//! was typed at its prompt and never sent, as `Draft: git push --force`:
//! the one fact about a pane that is nowhere else in the window once the
//! keyboard has left it. And, while the row is unread, what the news was —
//! `Done`, `Failed`, `Rang the bell` — which is what the badge is a badge
//! of. Both go the moment somebody looks.

use std::path::Path;

use crookui_core::elements::{MouseStateHandle, Padding};
use crookui_core::fonts::{FamilyId, Properties, Weight};
use crookui_core::prelude::*;

use crate::git::{DiffStats, GitFacts, Head, SinceBase};
use crate::settings::{Granularity, PrimaryInfo, Subtitle, TabOptions, resolve_subtitle};
use crate::tab::{AgentSession, AgentStatus, Pane, PaneId, PullRequestCheck, Tab};
use crate::theme::theme;

use super::action::WorkspaceAction;

/// The height a metadata line is pinned to, whether or not it has chips in it.
///
/// Warp's `METADATA_ROW_HEIGHT = BADGE_ICON_SIZE + 2`. Fixed on purpose:
/// letting it size to content means every arriving diff stat, and every flick
/// of the "Diff stats" toggle, reflows the entire list.
pub(super) const METADATA_ROW_HEIGHT: f32 = 14.;

/// One line of a row: a name, a path or a branch, and which end of it gives
/// way when the row is too narrow.
#[derive(Clone)]
pub(super) struct RowLine {
    text: String,
    is_branch: bool,
    cut: Cut,
}

impl RowLine {
    /// A name, which loses its end: what it starts with is what it is.
    pub(super) fn plain(text: String) -> Self {
        Self {
            text,
            is_branch: false,
            cut: Cut::End,
        }
    }

    /// A path, which loses its start: the directory a person is in is the
    /// last component, and `…/crook/app/src` says where they are where
    /// `~/work/crook/app/…` does not.
    pub(super) fn path(text: String) -> Self {
        Self {
            text,
            is_branch: false,
            cut: Cut::Start,
        }
    }

    pub(super) fn branch(name: &str) -> Self {
        Self {
            text: name.to_owned(),
            is_branch: true,
            cut: Cut::End,
        }
    }

    /// The line as elements: the branch mark, then the text.
    ///
    /// The mark is `size - 2` and sits 2px from the text, which is Warp's
    /// `render_git_branch_text` — 10px beside a 12pt title, 9px beside an 11pt
    /// metadata line.
    pub(super) fn render(
        self,
        size: f32,
        color: Color,
        weight: Weight,
        ui: FamilyId,
    ) -> Box<dyn Element> {
        // A line that outruns the row is marked with an ellipsis where the
        // room does, not cut mid-word under the close button — measured by
        // the shaper, which is what retired the character budgets that used
        // to guess at this.
        let text = Text::new(self.text, ui, size)
            .with_color(color)
            .with_style(Properties {
                weight,
                ..Default::default()
            })
            .with_ellipsis(self.cut)
            .finish();
        if !self.is_branch {
            return text;
        }

        Flex::row()
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(2.)
            .with_child(branch_mark(size - 2., color))
            // Yields its width to nothing else on the line, but clips rather
            // than pushing the mark off the row.
            .with_child(Shrinkable::new(1., text).finish())
            .finish()
    }
}

/// The three facts every row is written out of, resolved once.
///
/// Resolved rather than looked up per line, because a row asks for two or
/// three of them and each one costs a path abbreviation or an `Option` walk.
pub(super) struct RowFacts {
    /// What the session is doing: the agent's own name for its work.
    command: String,
    /// Where it is working, already abbreviated and cut to fit.
    directory: Option<String>,
    /// The machine it is working on, short, when that is not this one: what
    /// the title line leads with.
    host: Option<String>,
    /// The branch it is on, if the directory is a repository.
    branch: Option<String>,
    /// What the agent is waiting for, while it is waiting, or what a
    /// notification nobody has seen yet said: the second line while it is
    /// there, in place of whatever the table put there.
    message: Option<String>,
    /// Whether [`Self::command`] is the directory's own name rather than a
    /// name the session has.
    ///
    /// What stops a row printing the same fact twice: with no name of its own
    /// the title becomes `crook`, and the line under it must not then be
    /// `~/work/crook`.
    command_is_the_directory: bool,
}

impl RowFacts {
    /// Reads a session and what git says about where it sits.
    ///
    pub(super) fn resolve(
        session: &AgentSession,
        facts: Option<&GitFacts>,
        home: Option<&Path>,
    ) -> Self {
        let (command, command_is_the_directory) = command_of(session, home);

        Self {
            command,
            command_is_the_directory,
            directory: session.shown_path(home),
            host: session
                .remote
                .as_ref()
                .map(|remote| remote.short_host().to_owned()),
            branch: facts
                .and_then(|facts| facts.branch.as_ref())
                .map(Head::label)
                .map(str::to_owned),
            message: session.row_message().map(str::to_owned),
        }
    }

    /// The same, with `summary` on the second line while the pane needs
    /// input: what the question its agent's hook is waiting on asks, in a
    /// line — see `control::ask::summary` — which says more than the
    /// "Claude needs your permission to use Bash" the agent said, and is the
    /// command the hook was handed rather than one the agent described.
    pub(super) fn asking(mut self, session: &AgentSession, summary: Option<&str>) -> Self {
        if let Some(summary) = summary
            && session.shown_status() == AgentStatus::NeedsInput
        {
            self.message = Some(summary.to_owned());
        }
        self
    }

    /// The same, with what a chat list would say under the name on the
    /// second line of a row nobody is looking at, when nothing has already
    /// taken it: the `draft` left at its prompt, else — while it is
    /// [unread](AgentSession::is_unread) — what the news was.
    ///
    /// `looking` is whether the row is the one in front of the person, which
    /// says neither: its prompt is on screen with the draft in it, and
    /// nothing in it is unseen.
    ///
    /// The draft before the news, a chat list's order and for its reason:
    /// the draft is the person's own unfinished business there, and the row
    /// still wears its badge for the news.
    pub(super) fn preview(
        mut self,
        session: &AgentSession,
        looking: bool,
        draft: Option<&str>,
    ) -> Self {
        if self.message.is_none() && !looking {
            self.message = draft
                .and_then(draft_line)
                .or_else(|| news_line(session).map(str::to_owned));
        }
        self
    }

    /// The machine the session is on, when it is not this one, as the title
    /// line leads with it.
    pub(super) fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    /// The title line, per "Pane title as".
    ///
    /// Every arm falls back to the command, because a row with no title line
    /// is not a row. Warp's `Branch` arm quietly prints the working directory
    /// with no branch mark outside a repository, which is its one surprise: a
    /// row never says "no branch".
    pub(super) fn title(&self, primary: PrimaryInfo) -> RowLine {
        match primary {
            PrimaryInfo::Command => RowLine::plain(self.command.clone()),
            PrimaryInfo::WorkingDirectory => self
                .directory
                .clone()
                .map_or_else(|| RowLine::plain(self.command.clone()), RowLine::path),
            // The fallback is the directory when there is one, and a
            // directory is cut from its start; a branch, or the name that
            // stands in for both, from its end.
            PrimaryInfo::Branch => match (self.branch.as_deref(), self.directory.clone()) {
                (Some(branch), _) if !branch.trim().is_empty() => RowLine::branch(branch),
                (_, Some(directory)) => RowLine::path(directory),
                (_, None) => RowLine::plain(self.command.clone()),
            },
        }
    }

    /// The description line: whichever of the command and the working
    /// directory the title did not take.
    pub(super) fn description(&self, primary: PrimaryInfo) -> Option<RowLine> {
        if let Some(message) = &self.message {
            return Some(RowLine::plain(message.clone()));
        }
        // Nothing at all when the title and the command are the same fact
        // spelled two ways: `crook` over `~/work/crook` is one thing taking two
        // lines, whichever of them the setting put on top. The branch line
        // below is untouched, and is a second fact.
        if self.command_is_the_directory {
            return None;
        }
        match primary {
            PrimaryInfo::Command => self.directory.clone().map(RowLine::path),
            PrimaryInfo::WorkingDirectory | PrimaryInfo::Branch => {
                Some(RowLine::plain(self.command.clone()))
            }
        }
    }

    /// The metadata line's left text: the branch, or the working directory
    /// when the branch is already the title.
    pub(super) fn metadata(&self, primary: PrimaryInfo) -> Option<RowLine> {
        match primary {
            PrimaryInfo::Command | PrimaryInfo::WorkingDirectory => {
                self.branch.as_deref().map(RowLine::branch)
            }
            PrimaryInfo::Branch => self.directory.clone().map(RowLine::path),
        }
    }

    /// A `Compact` row's second line, per "Additional metadata".
    ///
    /// Read through [`resolve_subtitle`] here as well as in the menu. Warp
    /// calls its `resolve_compact_subtitle` at both sites for the same reason:
    /// a menu that checked the stored value would put a tick beside an option
    /// the row is silently overriding.
    pub(super) fn subtitle(&self, options: TabOptions) -> Option<RowLine> {
        if let Some(message) = &self.message {
            return Some(RowLine::plain(message.clone()));
        }
        match resolve_subtitle(options.primary_info, options.subtitle) {
            // Warp's `compact_branch_subtitle_display`: the branch, else the
            // directory, else no second line at all — but not the directory
            // under a title that already is it. Branch is the subtitle a
            // directory title is paired with by default, so a pane outside
            // any repository printed `~/Downloads` on both lines.
            Subtitle::Branch => self.branch.as_deref().map(RowLine::branch).or_else(|| {
                (options.primary_info != PrimaryInfo::WorkingDirectory)
                    .then(|| self.directory.clone().map(RowLine::path))
                    .flatten()
            }),
            Subtitle::WorkingDirectory => self.directory.clone().map(RowLine::path),
            // The same rule as the description line: a compact row asked for
            // the command, and a command that is only the directory restated
            // is a second line saying what the first one said.
            Subtitle::Command if self.command_is_the_directory => None,
            Subtitle::Command => Some(RowLine::plain(self.command.clone())),
        }
    }
}

/// How much of a draft a row is handed. The row cuts the line to its own
/// width; this only keeps a pasted file from being shaped whole for one line
/// of it.
const DRAFT_CHARACTERS: usize = 200;

/// What a row says for `draft`, the text left unsent at a pane's prompt:
/// `Draft: ` and its first line with something on it, or `None` for a
/// prompt with nothing typed.
///
/// One line, with its runs of blanks closed up: a heredoc or a pasted block
/// is a draft too, and the row has one line for it.
pub(super) fn draft_line(draft: &str) -> Option<String> {
    let line = draft.lines().find(|line| !line.trim().is_empty())?;
    let mut said: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((at, _)) = said.char_indices().nth(DRAFT_CHARACTERS) {
        said.truncate(at);
    }
    Some(format!("Draft: {said}"))
}

/// What the news on an unread row was, in a word or three, or `None` for a
/// row that is not unread or whose news has words of its own — a
/// notification's, which [`AgentSession::row_message`] already gave the
/// line.
///
/// Read off the status as well as the cause: the attention outlives the
/// moment it was set, and an agent that stopped, was not looked at and went
/// back to work is not done.
pub(super) fn news_line(session: &AgentSession) -> Option<&'static str> {
    use crate::tab::Attention;

    if !session.is_unread(false) {
        return None;
    }
    match (session.attention.as_ref()?, session.status) {
        (Attention::Bell, _) => Some("Rang the bell"),
        (Attention::StatusChange, AgentStatus::Idle) => Some("Done"),
        (Attention::StatusChange, AgentStatus::Failed) => Some("Failed"),
        (Attention::StatusChange | Attention::Notification(_) | Attention::Asked, _) => None,
    }
}

/// What a row calls a session: the name it has, else its directory's.
///
/// The row's "Command / Conversation" fact, and what a desktop notification
/// names the pane by: a banner that named it any other way — the `agent 1`
/// a shell at a prompt was born as, while its row says `app` — would name a
/// tab nobody can find.
pub(super) fn row_name(session: &AgentSession, home: Option<&Path>) -> String {
    command_of(session, home).0
}

/// [`row_name`], and whether it is the directory's own name rather than a
/// name the session has.
///
/// A name the session has, else the directory's own — `agent 3` is the last
/// resort it always was, and now reaches only a pane with no name, no
/// program and nowhere to be.
fn command_of(session: &AgentSession, home: Option<&Path>) -> (String, bool) {
    if let Some(name) = session.name() {
        return (name.to_owned(), false);
    }
    match session.directory_label(home) {
        Some(label) => (label, true),
        None => (session.display_title().to_owned(), false),
    }
}

/// The chips a row is allowed to draw, after the toggles have had their say.
///
/// Resolved before the row is built rather than inside it, because "is there
/// anything to show" decides whether the metadata line reserves a gap.
#[derive(Default)]
pub(super) struct Chips {
    diff: Option<DiffChip>,
    pull_request: Option<String>,
    /// What makes the pull request chip a link: the pane it opens the pull
    /// request of, and the chip's own mouse state. `None` on the card, which
    /// is torn down the moment the pointer leaves the row for it and so has
    /// nothing a press could land on.
    link: Option<(PaneId, MouseStateHandle)>,
}

impl Chips {
    pub(super) fn resolve(
        session: &AgentSession,
        facts: Option<&GitFacts>,
        options: TabOptions,
    ) -> Self {
        Self {
            diff: options
                .show_diff_stats
                .then(|| facts.and_then(DiffChip::of))
                .flatten(),
            // What the agent said its pull request is, when it has said —
            // see `AgentSession::pull_request`. Crook asks no forge for one.
            pull_request: options
                .show_pr_link
                .then(|| session.pull_request_label())
                .flatten(),
            link: None,
        }
    }

    /// The same chips, with the pull request one made a link that opens
    /// `pane`'s pull request.
    pub(super) fn linked(self, pane: PaneId, state: MouseStateHandle) -> Self {
        Self {
            link: Some((pane, state)),
            ..self
        }
    }

    /// Every chip the data supports, with no reference to the "Show" toggles.
    ///
    /// What the hover card draws. Warp's `render_terminal_detail_section`
    /// ignores `show_pr_link` and `show_diff_stats` outright: those two
    /// settings govern the row, and the card is what the row could not fit.
    pub(super) fn everything(session: &AgentSession, facts: Option<&GitFacts>) -> Self {
        Self {
            diff: facts.and_then(DiffChip::of),
            pull_request: session.pull_request_label(),
            link: None,
        }
    }

    /// Whether these chips draw the pull request as a link.
    pub(super) fn has_link(&self) -> bool {
        self.pull_request.is_some() && self.link.is_some()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.diff.is_none() && self.pull_request.is_none()
    }

    /// The chips, in Warp's order: diff stats first, then the pull request.
    ///
    /// In the card the diff chip may give up the words at its end — see
    /// [`Room::Card`] — which only a chip laid out against a width can do, so
    /// there it is flexible and the caller has to hand this a bounded one. On
    /// the row it is measured free, as it always was, and its wording is what
    /// keeps it in bounds.
    pub(super) fn render(&self, room: Room, ui: FamilyId) -> Option<Box<dyn Element>> {
        if self.is_empty() {
            return None;
        }

        let mut row = Flex::row()
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(4.);
        if let Some(diff) = &self.diff {
            let chip = diff_chip(diff, room, ui);
            row.add_child(match room {
                Room::Row => chip,
                Room::Card => Shrinkable::new(1., chip).finish(),
            });
        }
        if let Some(label) = self.pull_request.clone() {
            row.add_child(match self.link.clone() {
                Some((pane, state)) => pull_request_link(label, pane, state, ui),
                None => pill(
                    pull_request_text(label, theme().text_muted, ui),
                    theme().overlay_1,
                ),
            });
        }
        Some(row.finish())
    }
}

/// What the diff chip counts.
///
/// `git diff --shortstat HEAD` alone goes blank the moment an agent commits —
/// exactly when there is most to look at. So a branch with commits of its own
/// counts from where it left its base instead, and says how many commits that
/// is; everywhere else — the base itself, a detached `HEAD`, a branch with
/// nothing committed yet — the chip is the plain count it always was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum DiffChip {
    /// The working tree against `HEAD`: `+12 -3`.
    Uncommitted(DiffStats),
    /// A branch's commits and every line since it left its base, committed or
    /// not: `2 commits, +40 -3 since main`.
    SinceBase(SinceBase),
}

impl DiffChip {
    /// The chip `facts` support, if any.
    ///
    /// A clean tree draws no chip at all, not a `0` — Warp filters the same
    /// way one layer up, which is why the "0" token its formatter can produce
    /// is unreachable from a row. Committed work always draws one: two commits
    /// whose lines cancel out are still two commits.
    pub(super) fn of(facts: &GitFacts) -> Option<Self> {
        if let Some(since) = &facts.since_base {
            return Some(Self::SinceBase(since.clone()));
        }
        facts
            .diff
            .filter(|diff| !diff.is_empty())
            .map(Self::Uncommitted)
    }

    /// The chip's text, piece by piece, each in its own colour.
    ///
    /// The numbers are [`DiffStats::tokens`], which omits a side that is zero,
    /// so a count since the base is `2 commits, +40` when nothing was removed —
    /// and `2 commits` alone when no line differs from the base, rather than a
    /// `0` that would read as "nothing happened".
    fn pieces(&self, room: Room) -> Vec<Piece> {
        let (stats, since) = match self {
            Self::Uncommitted(stats) => (*stats, None),
            Self::SinceBase(since) => (since.diff, Some(since)),
        };
        // Not `is_empty`, which counts files too: a branch whose only change
        // is a binary or a mode has a file and no lines, and the `0` its
        // tokens would say is not what two commits are worth.
        let lines = stats.lines_added > 0 || stats.lines_removed > 0;
        let numbers = (lines || since.is_none()).then(|| stats.tokens());

        let mut pieces = Vec::new();
        if let Some(since) = since {
            let noun = if since.commits == 1 {
                "commit"
            } else {
                "commits"
            };
            let comma = if numbers.is_some() { "," } else { "" };
            pieces.push(Piece::words(format!("{} {noun}{comma}", since.commits)));
        }
        pieces.extend(numbers.into_iter().flatten().map(Piece::number));
        if let (Some(since), Room::Card) = (since, room) {
            pieces.push(Piece {
                gives_way: true,
                ..Piece::words(format!("since {}", since.base))
            });
        }
        pieces
    }
}

/// Where a chip is drawn, which decides how much of it is said.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Room {
    /// A row's metadata line, which the chip shares with the branch.
    ///
    /// The line is about 170 pixels in a 248-pixel panel, and a whole `2
    /// commits, +40 -3 since main` is most of it — the branch beside it would
    /// be cut to its mark. So the row leaves the base out: the branch is on the
    /// same line to say what the commits are on, and the card says what they
    /// are counted from. What is left is never cut, as the plain chip never was:
    /// the numbers are what the chip is for, and the branch is what gives way.
    Row,
    /// The hover card, which has the room the row does not — and says the
    /// base, since that is what the row left out. In a window narrow enough to
    /// narrow the card, the base's name is what gives way, cut with a mark,
    /// before the numbers do.
    Card,
}

/// One run of a chip's text.
struct Piece {
    text: String,
    tint: Tint,
    /// Whether it is cut, with a mark, when the chip has less room than it
    /// needs: only the base's name, which only the card says.
    gives_way: bool,
}

impl Piece {
    fn words(text: String) -> Self {
        Self {
            text,
            tint: Tint::Words,
            gives_way: false,
        }
    }

    /// A signed count, coloured by its sign, as the plain chip always was.
    fn number(text: String) -> Self {
        let tint = if text.starts_with('+') {
            Tint::Added
        } else if text.starts_with('-') {
            Tint::Removed
        } else {
            Tint::Words
        };
        Self {
            text,
            tint,
            gives_way: false,
        }
    }
}

/// A piece's colour and weight.
#[derive(Copy, Clone)]
enum Tint {
    /// Muted and regular, for what is only there to say what a number counts.
    Words,
    /// Lines added.
    Added,
    /// Lines removed.
    Removed,
}

/// The pull request chip on a row: a pill that lights under the pointer and
/// opens the pull request when pressed.
///
/// The row under it focuses the pane on a press, so the row's own handler
/// stands aside while this is hovered — the close button's arrangement, and
/// for its reason.
fn pull_request_link(
    label: String,
    pane: PaneId,
    state: MouseStateHandle,
    ui: FamilyId,
) -> Box<dyn Element> {
    Hoverable::new(state, move |state| {
        let hovered = state.is_hovered();
        pill(
            pull_request_text(
                label.clone(),
                if hovered {
                    theme().text_primary
                } else {
                    theme().text_muted
                },
                ui,
            ),
            if hovered {
                theme().overlay_3
            } else {
                theme().overlay_1
            },
        )
    })
    .on_click(move |_, ctx, _| {
        ctx.dispatch_typed_action(WorkspaceAction::OpenPullRequest(pane));
    })
    .finish()
}

/// The widest a pull request chip's label is drawn, in pixels.
///
/// About `github.example.com #12` at the chip's size: room for any
/// github.com label and most hosts, and narrow enough that the chip beside a
/// diff count leaves the row's own text some of the line. The metadata line
/// lays a chip out at its natural width and gives way only on the left, so
/// without this a long label pushed the row's text to nothing and the chip
/// past the panel's edge.
pub(super) const PULL_REQUEST_LABEL_WIDTH: f32 = 100.;

/// A pull request chip's label, cut at [`PULL_REQUEST_LABEL_WIDTH`].
///
/// At the start, when it is cut: the end of a host is the part that says
/// whose it is, and the number is the part that says which.
fn pull_request_text(label: String, color: Color, ui: FamilyId) -> Box<dyn Element> {
    ConstrainedBox::new(
        Text::new(label, ui, crate::style::text::CAPTION)
            .with_color(color)
            .with_ellipsis(Cut::Start)
            .finish(),
    )
    .with_max_width(PULL_REQUEST_LABEL_WIDTH)
    .finish()
}

/// A chip's box: Warp's `render_badge_container`.
///
/// Lit under the pointer only when a press on it does something, which is
/// the pull request's and no other: the diff count has no code-review panel
/// to open, and a box that lights up under the pointer and then does nothing
/// is a worse lie than one that does not.
fn pill(content: Box<dyn Element>, background: Color) -> Box<dyn Element> {
    Container::new(content)
        .with_padding(Padding {
            top: 1.,
            left: 4.,
            bottom: 1.,
            right: 4.,
        })
        .with_background_color(background)
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
            crate::style::radius::SMALL,
        )))
        .finish()
}

/// `+12 -3`, or `2 commits, +40 -3` and in the card `… since main`, each
/// piece in its own colour.
fn diff_chip(chip: &DiffChip, room: Room, ui: FamilyId) -> Box<dyn Element> {
    let mut row = Flex::row().with_cross_axis_alignment(CrossAxisAlignment::Center);

    for (index, piece) in chip.pieces(room).into_iter().enumerate() {
        if index > 0 {
            row.add_child(Text::new(" ", ui, crate::style::text::CAPTION).finish());
        }

        let (color, weight) = match piece.tint {
            Tint::Words => (theme().text_muted, Weight::Normal),
            Tint::Added => (theme().diff_added, Weight::Semibold),
            Tint::Removed => (theme().diff_removed, Weight::Semibold),
        };
        let text = Text::new(piece.text, ui, crate::style::text::CAPTION)
            .with_color(color)
            .with_style(Properties {
                weight,
                ..Default::default()
            });
        // Flexible, which only the card can afford: it lays the chip out
        // against a width, where the row measures it free.
        row.add_child(if piece.gives_way {
            Shrinkable::new(1., text.with_ellipsis(Cut::End).finish()).finish()
        } else {
            text.finish()
        });
    }

    pill(row.finish(), theme().overlay_1)
}

/// How heavy the branch mark's stroke is, in Lucide's 24-unit grid.
///
/// Above Lucide's own 2, because this is the smallest icon in the interface —
/// eight pixels beside a ten-pixel subtitle — and at eight pixels a 0.67px
/// stroke leaves the two nodes as grey smudges rather than as circles.
const BRANCH_STROKE_WIDTH: f32 = 2.75;

/// The mark that says a line is a branch and not a path.
///
/// Warp draws `UiIcon::GitBranch` from an SVG at `font_size - 2`, and so does
/// this now: it is Lucide's `git-branch`, at the same size, where three
/// rectangles used to stand in for one because there was no way to draw a
/// path. The slot is the size it always was, which is what keeps the two
/// ports' rows the same width.
fn branch_mark(size: f32, color: Color) -> Box<dyn Element> {
    Icon::new(Lucide::GitBranch, size)
        .with_stroke_width(BRANCH_STROKE_WIDTH)
        .with_color(color)
        .finish()
}

/// How wide the hover card is. Warp's `DETAIL_SIDECAR_DEFAULT_WIDTH`.
pub(super) const CARD_WIDTH: f32 = 320.;

/// Warp's `DETAIL_SIDECAR_SECTION_PADDING`, inside each section rather than
/// around the card, because a card can hold more than one of them.
const CARD_SECTION_PADDING: f32 = 12.;

/// One pane, as the hover card describes it.
///
/// A card is a list of these. Which panes go in it is granularity's to say —
/// see [`detail_card`] — and neither this nor the card knows the difference.
pub(super) struct DetailSection<'a> {
    /// The pane's agent and what it is working on.
    pub(super) session: &'a AgentSession,
    /// What git says about where that session sits.
    pub(super) facts: Option<&'a GitFacts>,
    /// What the agent is doing.
    pub(super) status: crate::tab::AgentStatus,
}

/// What the row could not fit, on hover.
///
/// Warp's detail sidecar, reduced to the sections Crook has data for. Two of
/// its rules are worth keeping exactly: it opens with no delay at all, and it
/// **ignores the "Show" toggles** — turning the chips off on the row leaves
/// them on in the card, because those two settings govern the row and this is
/// not the row. Only "Show details on hover" gates the card itself.
///
/// The third rule is why this takes a list. Warp's sidecar target follows the
/// granularity: `Pane` in `Panes` view, where the row already stands for one
/// pane, and `Tab` in `Tabs` view, where the list shows one row per tab and
/// *drops* the rest of its panes — no count, no expander, nothing. The card is
/// the only place those panes surface, so in that view it carries a section
/// per visible pane, divided by hairlines.
///
/// One card for both layouts. What differs between them is where it is
/// anchored — below a strip row, beside a panel row — and that is the caller's
/// to decide, because only the caller knows which side the panel is on.
pub(super) fn detail_card(
    sections: &[DetailSection<'_>],
    home: Option<&Path>,
    ui: FamilyId,
) -> Box<dyn Element> {
    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);

    for (index, section) in sections.iter().enumerate() {
        if index > 0 {
            column.add_child(section_divider());
        }
        column.add_child(detail_section(section, home, ui));
    }

    ConstrainedBox::new(
        Container::new(column.finish())
            .with_background_color(theme().surface_raised)
            .with_border(Border::all(1.).with_border_color(theme().overlay_2))
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                crate::style::radius::SMALL,
            )))
            .finish(),
    )
    .with_width(CARD_WIDTH)
    .finish()
}

/// Which of a tab's panes the card that opened over `pane`'s row describes.
///
/// Warp's `detail_target_for_hovered_row` followed by
/// `visible_pane_ids_for_detail_target`, and the whole of why granularity
/// reaches the card at all. In `Panes` a row is a pane and the card is that
/// pane. In `Tabs` a row is a tab whose other panes were dropped from the
/// list entirely — so the card is the tab, every visible pane of it, in the
/// order the tab holds them.
///
/// Warp's target additionally collapses to nothing when *any* pane in the tab
/// is of a kind with no sidecar. Every Crook pane is an agent session, so that
/// clause has nothing to exclude and is not written here.
pub(super) fn detail_panes(tab: &Tab, pane: PaneId, granularity: Granularity) -> Vec<&Pane> {
    // Never the settings pane: the card exists to show what a row had no room
    // for, and a settings row has nothing behind its one line. Filtered here
    let panes: Vec<&Pane> = match granularity {
        Granularity::Panes => tab.panes().get(pane).into_iter().collect(),
        Granularity::Tabs => tab.panes().iter().collect(),
    };
    panes
}

/// The hairline between two sections of a card.
fn section_divider() -> Box<dyn Element> {
    ConstrainedBox::new(
        Container::new(Empty::new().finish())
            .with_background_color(theme().overlay_2)
            .finish(),
    )
    .with_height(1.)
    .finish()
}

/// One pane's paragraph of a card.
fn detail_section(
    section: &DetailSection<'_>,
    home: Option<&Path>,
    ui: FamilyId,
) -> Box<dyn Element> {
    let DetailSection {
        session,
        facts,
        status,
    } = *section;

    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
        .with_spacing(4.)
        .with_child(
            Text::new(
                session.display_title().to_owned(),
                ui,
                crate::style::text::BODY,
            )
            .with_color(theme().text_primary)
            .with_ellipsis(Cut::End)
            .finish(),
        );

    if let Some(friendly) = session.shown_path(home) {
        column.add_child(
            Text::new(friendly, ui, crate::style::text::BODY)
                .with_color(theme().text_muted)
                .with_ellipsis(Cut::Start)
                .finish(),
        );
    }

    // The whole name, where the row had room for only its first part.
    if let Some(remote) = &session.remote {
        column.add_child(
            Text::new(format!("on {}", remote.host), ui, crate::style::text::BODY)
                .with_color(theme().text_muted)
                .with_ellipsis(Cut::End)
                .finish(),
        );
    }

    if let Some(branch) = facts.and_then(|facts| facts.branch.as_ref()) {
        column.add_child(RowLine::branch(branch.label()).render(
            12.,
            theme().text_muted,
            Weight::Normal,
            ui,
        ));
    }

    // Where the work came from, when it was not a person: a tab another
    // pane's agent opened is one nobody in the room asked for by hand, and
    // the card is where a row says what it could not fit.
    if let Some(lineage) = &session.spawned_by {
        column.add_child(
            Text::new(
                format!("opened by {}", lineage.title),
                ui,
                crate::style::text::BODY,
            )
            .with_color(theme().text_muted)
            .with_ellipsis(Cut::End)
            .finish(),
        );
    }

    let mut footer = Flex::row()
        .with_main_axis_size(MainAxisSize::Max)
        .with_main_axis_alignment(MainAxisAlignment::SpaceBetween)
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_child(
            Text::new(
                format!("agent \u{b7} {}", status.label()),
                ui,
                crate::style::text::CAPTION,
            )
            .with_color(theme().text_muted)
            .finish(),
        );
    if let Some(chips) = Chips::everything(session, facts).render(Room::Card, ui) {
        // Flexible, so the chips are laid out against what the status leaves
        // of a card a narrow window has narrowed — which is what lets the
        // base's name give way rather than the chip running off the card.
        // The padding keeps the two apart when it does.
        footer.add_child(
            Shrinkable::new(1., Container::new(chips).with_padding_left(4.).finish()).finish(),
        );
    }
    column.add_child(footer.finish());

    // The whole address, where there is room for it. The chip is a label,
    // and a label can be made to look like anything; this is where the link
    // goes, readable before anybody presses it. Cut at the end, which keeps
    // the host.
    if let Some(pull_request) = &session.pull_request {
        column.add_child(
            Text::new(pull_request.url.clone(), ui, crate::style::text::CAPTION)
                .with_color(theme().text_muted)
                .with_ellipsis(Cut::End)
                .finish(),
        );
    }

    // What the last "Check pull request" found, until the next press: the
    // card is where a row says what it had no room for, and a state the row
    // never shows is the plainest case of that.
    if let Some(check) = session
        .pull_request
        .as_ref()
        .and_then(|pull_request| pull_request.check.as_ref())
    {
        column.add_child(
            Text::new(check.summary(), ui, crate::style::text::CAPTION)
                .with_color(check_color(check))
                .with_ellipsis(Cut::End)
                .finish(),
        );
    }

    Container::new(column.finish())
        .with_uniform_padding(CARD_SECTION_PADDING)
        .finish()
}

/// The colour a check's line is printed in: the diff's red for anything that
/// failed — a check, or the asking — its green for a pull request whose
/// checks all passed, and muted for the rest, which is waiting or has
/// nothing to judge.
fn check_color(check: &PullRequestCheck) -> Color {
    match check {
        PullRequestCheck::Failed(_) => theme().diff_removed,
        PullRequestCheck::Answered(found) if found.checks.failing > 0 => theme().diff_removed,
        PullRequestCheck::Answered(found)
            if found.checks.total() > 0 && found.checks.pending == 0 =>
        {
            theme().diff_added
        }
        _ => theme().text_muted,
    }
}

/// The fixed-height metadata line: text on the left, chips pushed to the right.
///
/// Both layouts draw this, and both need it height-locked for the same reason:
/// a chip appearing, disappearing or being switched off must not resize the
/// row it is in.
pub(super) fn metadata_line(
    left: Option<RowLine>,
    chips: &Chips,
    ui: FamilyId,
) -> Box<dyn Element> {
    let mut row = Flex::row()
        .with_main_axis_size(MainAxisSize::Max)
        .with_main_axis_alignment(MainAxisAlignment::SpaceBetween)
        .with_cross_axis_alignment(CrossAxisAlignment::Center);

    // Shrinkable, so the text clips before it ever squeezes a chip.
    row.add_child(match left {
        Some(left) => Shrinkable::new(
            1.,
            left.render(
                crate::style::text::CAPTION,
                theme().text_muted,
                Weight::Normal,
                ui,
            ),
        )
        .finish(),
        None => Empty::new().finish(),
    });

    if let Some(chips) = chips.render(Room::Row, ui) {
        // The padding is part of the right element's natural width, so
        // SpaceBetween keeps a 4px gap even when the left text has collapsed
        // to nothing.
        row.add_child(Container::new(chips).with_padding_left(4.).finish());
    }

    ConstrainedBox::new(row.finish())
        .with_height(METADATA_ROW_HEIGHT)
        .finish()
}

/// When something last happened in a row, the way a chat list says it: the
/// time of day for today, the day of the week for the six days before, and
/// the date for anything older.
///
/// A time and not "2 minutes ago", so that a row is right for as long as it
/// stands: the window keeps no timer to redraw a list of ages by, and an
/// age nobody redrew is wrong within the minute. This goes stale once, at
/// midnight, when today's times become a weekday at the next frame.
pub(super) fn activity_label(at: std::time::SystemTime, now: std::time::SystemTime) -> String {
    let local = |time| chrono::DateTime::<chrono::Local>::from(time);
    activity_label_in(local(at), local(now))
}

/// [`activity_label`] in whichever zone both instants are given in.
fn activity_label_in<Zone: chrono::TimeZone>(
    at: chrono::DateTime<Zone>,
    now: chrono::DateTime<Zone>,
) -> String
where
    Zone::Offset: std::fmt::Display,
{
    let days = (now.date_naive() - at.date_naive()).num_days();
    let format = match days {
        // Today, and a clock set back since: a time is all there is to say.
        ..=0 => "%H:%M",
        1..=6 => "%a",
        _ => "%b %-d",
    };
    at.format(format).to_string()
}

#[cfg(test)]
mod activity_tests {
    use super::activity_label_in;
    use chrono::{TimeZone as _, Utc};

    fn at(day: u32, hour: u32, minute: u32) -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, minute, 0)
            .single()
            .expect("a real instant")
    }

    #[test]
    fn today_is_a_time_of_day() {
        assert_eq!("09:05", activity_label_in(at(3, 9, 5), at(3, 23, 59)));
    }

    #[test]
    fn late_last_night_is_a_weekday_and_not_a_time() {
        // Twenty minutes ago by the clock, and yesterday by the calendar:
        // "23:50" beside rows that say "00:10" would read as later today.
        assert_eq!("Wed", activity_label_in(at(2, 23, 50), at(3, 0, 10)));
    }

    #[test]
    fn the_same_weekday_a_week_ago_is_a_date() {
        // "Thu" on a Thursday would be read as today.
        assert_eq!("Fri", activity_label_in(at(4, 12, 0), at(10, 12, 0)));
        assert_eq!(
            "Nov 26",
            activity_label_in(at(3, 12, 0) - chrono::Days::new(7), at(3, 12, 0))
        );
    }

    #[test]
    fn a_clock_set_back_still_says_a_time() {
        assert_eq!("12:00", activity_label_in(at(4, 12, 0), at(3, 12, 0)));
    }
}

#[cfg(test)]
mod naming_tests {
    use super::*;
    use crate::tab::AgentStatus;
    use std::path::PathBuf;

    fn session(directory: &str) -> AgentSession {
        let mut session = AgentSession::new("agent 3");
        session.working_directory = Some(PathBuf::from(directory));
        session
    }

    fn facts(session: &AgentSession) -> RowFacts {
        RowFacts::resolve(session, None, Some(Path::new("/Users/eugen")))
    }

    /// A tab at a prompt is about where it is, and says so once.
    ///
    /// The row used to read `agent 3` over `~/work/crook`: a placeholder that
    /// named nothing, above the only fact on the row. Now the fact is the
    /// title, and the line that repeated it is gone.
    #[test]
    fn a_tab_with_no_name_is_called_after_its_directory_once() {
        let facts = facts(&session("/Users/eugen/work/crook"));
        assert_eq!(facts.title(PrimaryInfo::Command).text, "crook");
        assert!(
            facts.description(PrimaryInfo::Command).is_none(),
            "`crook` over `~/work/crook` is one fact printed twice"
        );
    }

    /// And once it is running something, that is what it is about — with the
    /// directory back underneath, because now they are two different facts.
    #[test]
    fn a_running_command_names_the_tab_and_the_path_comes_back() {
        let mut session = session("/Users/eugen/work/crook");
        session.running_command = Some("cargo test".to_owned());
        let facts = facts(&session);
        assert_eq!(facts.title(PrimaryInfo::Command).text, "cargo test");
        assert_eq!(
            facts
                .description(PrimaryInfo::Command)
                .map(|line| line.text),
            Some("~/work/crook".to_owned())
        );
    }

    /// The setting that puts the directory on top must not then print its own
    /// short name underneath.
    #[test]
    fn the_directory_is_not_repeated_whichever_line_it_is_on() {
        let facts = facts(&session("/Users/eugen/work/crook"));
        assert_eq!(
            facts.title(PrimaryInfo::WorkingDirectory).text,
            "~/work/crook"
        );
        assert!(facts.description(PrimaryInfo::WorkingDirectory).is_none());

        // Nor on a compact row's second line, where the branch it is paired
        // with by default falls back to the directory when there is none.
        let compact = TabOptions {
            primary_info: PrimaryInfo::WorkingDirectory,
            subtitle: Subtitle::Branch,
            ..TabOptions::default()
        };
        assert!(facts.branch.is_none(), "a pane outside any repository");
        assert!(facts.subtitle(compact).is_none());
        // Under any other title the directory is still the fallback.
        let by_command = TabOptions {
            primary_info: PrimaryInfo::Command,
            ..compact
        };
        assert_eq!(
            facts.subtitle(by_command).map(|line| line.text),
            Some("~/work/crook".to_owned())
        );
    }

    /// A question beats a place: while the agent is waiting and has said
    /// what for, that is the second line in both densities, and the title
    /// stays what it was. The directory comes back when the message goes,
    /// which `AgentSession::message` ties to the status leaving `NeedsInput`
    /// or `Failed`.
    #[test]
    fn a_draft_is_one_line_with_its_blanks_closed_up() {
        assert_eq!(draft_line(""), None);
        assert_eq!(draft_line("  \n\t\n"), None, "blanks are not a draft");
        assert_eq!(
            draft_line("git   push \t--force").as_deref(),
            Some("Draft: git push --force")
        );
        assert_eq!(
            draft_line("\n  cat <<EOF\nhello\nEOF").as_deref(),
            Some("Draft: cat <<EOF"),
            "the first line with something on it"
        );
        let long = "я".repeat(5000);
        let said = draft_line(&long).expect("a draft");
        assert_eq!(said.chars().count(), "Draft: ".len() + DRAFT_CHARACTERS);
    }

    #[test]
    fn the_news_on_an_unread_row_is_named_and_a_row_that_asks_has_none() {
        use crate::tab::Attention;

        let mut session = AgentSession::new("agent 1");
        assert_eq!(news_line(&session), None, "nothing happened");

        session.attention = Some(Attention::StatusChange);
        assert_eq!(news_line(&session), Some("Done"));
        session.status = AgentStatus::Failed;
        assert_eq!(news_line(&session), Some("Failed"));
        // Stopped, was not looked at, and went back to work: not done.
        session.status = AgentStatus::Running;
        assert_eq!(news_line(&session), None);

        session.attention = Some(Attention::Bell);
        assert_eq!(news_line(&session), Some("Rang the bell"));

        // A notification has words of its own, which already have the line.
        session.attention = Some(Attention::Notification("tests passed".to_owned()));
        assert_eq!(news_line(&session), None);

        // A question outranks the news of it.
        session.attention = Some(Attention::Bell);
        session.status = AgentStatus::NeedsInput;
        assert_eq!(news_line(&session), None);
    }

    #[test]
    fn a_row_nobody_is_at_says_its_draft_then_its_news_and_the_row_in_front_neither() {
        use crate::tab::Attention;

        fn preview(session: &AgentSession, looking: bool, draft: Option<&str>) -> Option<String> {
            facts(session)
                .preview(session, looking, draft)
                .description(PrimaryInfo::Command)
                .map(|line| line.text)
        }

        let mut session = session("/Users/eugen/work/crook");
        session.custom_title = Some("deploy".to_owned());
        session.attention = Some(Attention::StatusChange);
        let table = facts(&session)
            .description(PrimaryInfo::Command)
            .map(|line| line.text);

        assert_eq!(preview(&session, false, None).as_deref(), Some("Done"));
        assert_eq!(
            preview(&session, false, Some("git push")).as_deref(),
            Some("Draft: git push"),
            "the draft before the news"
        );
        assert_eq!(
            preview(&session, true, Some("git push")),
            table,
            "the row in front"
        );

        // What the agent asks keeps the line from both.
        session.status = AgentStatus::NeedsInput;
        session.message = Some("run rm -rf build?".to_owned());
        assert_eq!(
            preview(&session, false, Some("git push")).as_deref(),
            Some("run rm -rf build?")
        );
    }

    #[test]
    fn what_the_agent_is_waiting_for_takes_the_second_line_while_it_waits() {
        let mut session = session("/Users/eugen/work/crook");
        session.derived_title = Some("port the tab bar".to_owned());
        session.status = AgentStatus::NeedsInput;
        session.message = Some("run rm -rf build?".to_owned());
        let options = TabOptions {
            primary_info: PrimaryInfo::Command,
            subtitle: Subtitle::Branch,
            ..TabOptions::default()
        };

        let waiting = facts(&session);
        assert_eq!(waiting.title(PrimaryInfo::Command).text, "port the tab bar");
        assert_eq!(
            waiting
                .description(PrimaryInfo::Command)
                .map(|line| line.text),
            Some("run rm -rf build?".to_owned())
        );
        assert_eq!(
            waiting.subtitle(options).map(|line| line.text),
            Some("run rm -rf build?".to_owned())
        );
        // Even where the table would print nothing: a directory-named tab
        // has no second line, and a question is not the directory again.
        session.derived_title = None;
        assert!(facts(&session).description(PrimaryInfo::Command).is_some());

        session.status = AgentStatus::Running;
        session.message = None;
        let working = facts(&session);
        assert_eq!(
            working.subtitle(options).map(|line| line.text),
            Some("~/work/crook".to_owned())
        );
    }

    /// While the agent's hook is waiting on a question and the pane needs
    /// input, the second line is the question as the hook handed it — the
    /// command — and not the sentence the agent's notification said, which
    /// names only the tool. Before the notice arrives, and once the agent is
    /// back at work, the line is what it would be without the question.
    #[test]
    fn the_row_says_which_command_while_the_pane_needs_input() {
        let mut session = session("/Users/eugen/work/crook");
        session.derived_title = Some("port the tab bar".to_owned());
        session.status = AgentStatus::NeedsInput;
        session.message = Some("Claude needs your permission to use Bash".to_owned());
        let options = TabOptions {
            primary_info: PrimaryInfo::Command,
            subtitle: Subtitle::Branch,
            ..TabOptions::default()
        };
        let asking = Some("Bash: rm -rf build");

        let waiting = facts(&session).asking(&session, asking);
        assert_eq!(
            waiting
                .description(PrimaryInfo::Command)
                .map(|line| line.text),
            Some("Bash: rm -rf build".to_owned())
        );
        assert_eq!(
            waiting.subtitle(options).map(|line| line.text),
            Some("Bash: rm -rf build".to_owned())
        );
        // The title stays the agent's name for its work.
        assert_eq!(waiting.title(PrimaryInfo::Command).text, "port the tab bar");

        // A question with nobody asked yet — the title's `✳` before the
        // notification — leaves the line to the table.
        session.status = AgentStatus::Idle;
        session.message = None;
        assert_eq!(
            facts(&session)
                .asking(&session, asking)
                .description(PrimaryInfo::Command)
                .map(|line| line.text),
            Some("~/work/crook".to_owned())
        );
        session.status = AgentStatus::Running;
        assert_eq!(
            facts(&session)
                .asking(&session, asking)
                .subtitle(options)
                .map(|line| line.text),
            Some("~/work/crook".to_owned())
        );
    }

    /// A shell on the far side of an `ssh`: the row says which machine, and
    /// prints the path as that machine said it — not cut down against this
    /// machine's home, which says nothing about where the far side keeps
    /// its own — and names the pane after it as it would a pane here.
    #[test]
    fn a_pane_on_another_machine_says_which_and_prints_its_path_as_that_machine_said_it() {
        let mut session = AgentSession::new("agent 3");
        session.set_remote(crate::tab::Remote {
            host: "buildbox.internal.example.com".to_owned(),
            directory: PathBuf::from("/Users/eugen/work/crook"),
        });
        session.running_command = Some("cargo test".to_owned());
        let running = facts(&session);

        assert_eq!(running.host(), Some("buildbox"));
        assert_eq!(running.title(PrimaryInfo::Command).text, "cargo test");
        assert_eq!(
            running
                .description(PrimaryInfo::Command)
                .map(|line| line.text),
            Some("/Users/eugen/work/crook".to_owned())
        );

        session.running_command = None;
        assert_eq!(facts(&session).title(PrimaryInfo::Command).text, "crook");
        // And a pane here says nothing about a machine.
        assert_eq!(
            facts(&self::session("/Users/eugen/work/crook")).host(),
            None
        );
    }

    /// Nowhere to be and nothing running: the placeholder is still the honest
    /// answer, because a row with no title line is not a row.
    #[test]
    fn the_placeholder_survives_where_there_is_nothing_else() {
        let facts = facts(&session("/"));
        assert_eq!(facts.title(PrimaryInfo::Command).text, "agent 3");
    }

    /// Warp's `branch_label_display`, and its one surprise is worth keeping:
    /// a directory outside a repository is *not* rendered as "no branch". The
    /// row falls back to the working directory with the icon suppressed — and
    /// cut from its start, as a path is — so a session outside a repository
    /// quietly shows a path.
    #[test]
    fn a_row_outside_a_repository_falls_back_to_its_working_directory() {
        let session = session("/Users/eugen/work/crook");
        let on = |branch: Option<&str>| {
            let git = GitFacts {
                branch: branch.map(|name| Head::Branch(name.to_owned())),
                ..GitFacts::default()
            };
            RowFacts::resolve(&session, Some(&git), Some(Path::new("/Users/eugen")))
                .title(PrimaryInfo::Branch)
        };

        let branch = on(Some("main"));
        assert!(branch.is_branch && branch.text == "main" && branch.cut == Cut::End);

        let outside = on(None);
        assert!(!outside.is_branch);
        assert_eq!(outside.text, "~/work/crook");
        assert_eq!(outside.cut, Cut::Start, "a path keeps its tail");

        // An empty branch is a read that produced nothing, not a branch.
        let blank = on(Some("   "));
        assert!(!blank.is_branch && blank.text == "~/work/crook");
    }
}

#[cfg(test)]
mod chip_tests {
    use super::*;

    /// What a chip says in `room`, spaced the way it is drawn.
    fn said(chip: &DiffChip, room: Room) -> String {
        chip.pieces(room)
            .into_iter()
            .map(|piece| piece.text)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// A branch with `commits` of its own and a clean tree on top of them.
    fn committed(commits: u32, lines_added: u32, lines_removed: u32) -> GitFacts {
        GitFacts {
            branch: Some(Head::Branch("agent/task".to_owned())),
            diff: Some(DiffStats::default()),
            since_base: Some(SinceBase {
                base: "main".to_owned(),
                commits,
                diff: DiffStats {
                    files_changed: 1,
                    lines_added,
                    lines_removed,
                },
            }),
            worktree: false,
        }
    }

    /// The row the item was about: everything committed, nothing left for
    /// `--shortstat HEAD` to count, and a chip all the same.
    #[test]
    fn a_branch_that_committed_everything_still_has_a_chip() {
        let chip = DiffChip::of(&committed(2, 40, 3)).expect("committed work draws a chip");

        assert_eq!(said(&chip, Room::Card), "2 commits, +40 -3 since main");
        assert_eq!(said(&chip, Room::Row), "2 commits, +40 -3");
    }

    #[test]
    fn one_commit_is_a_commit_and_a_side_that_is_zero_is_left_out() {
        let chip = DiffChip::of(&committed(1, 12, 0)).expect("committed work draws a chip");

        assert_eq!(said(&chip, Room::Card), "1 commit, +12 since main");
    }

    /// Two commits whose lines cancel out are still two commits — and not
    /// `0`, which would read as nothing having happened.
    #[test]
    fn commits_whose_lines_cancel_out_are_counted_without_a_zero() {
        let chip = DiffChip::of(&committed(3, 0, 0)).expect("committed work draws a chip");

        assert_eq!(said(&chip, Room::Row), "3 commits");
        assert_eq!(said(&chip, Room::Card), "3 commits since main");
    }

    /// The base itself, a detached head, a branch with nothing committed:
    /// everywhere there is no count since the base, the chip is the plain count.
    #[test]
    fn with_nothing_committed_since_the_base_the_chip_is_what_it_always_was() {
        let dirty = GitFacts {
            diff: Some(DiffStats {
                files_changed: 2,
                lines_added: 12,
                lines_removed: 3,
            }),
            ..GitFacts::default()
        };
        let chip = DiffChip::of(&dirty).expect("a dirty tree draws a chip");
        assert_eq!(said(&chip, Room::Row), "+12 -3");
        assert_eq!(said(&chip, Room::Card), "+12 -3");

        let clean = GitFacts {
            diff: Some(DiffStats::default()),
            ..GitFacts::default()
        };
        assert_eq!(DiffChip::of(&clean), None, "a clean tree drew a chip");
    }
}
