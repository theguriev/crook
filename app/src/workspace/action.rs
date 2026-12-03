//! What the header can be asked to do.
//!
//! A view handles exactly one action type — dispatch keys on the action's
//! `TypeId` and stops at the first view registered for it — so the workspace's
//! own vocabulary has to be one enum. It is *this* enum rather than
//! [`TabAction`], and that is the point: [`TabAction`] stays the strip's
//! vocabulary, tested with no window, and `TabStrip::apply` never has to grow
//! an arm for a menu it does not know exists. Warp draws the same line in the
//! other direction, with one `WorkspaceAction` that carries tab actions and
//! vertical-tab display options side by side.

use crook_terminal::BlockId;

use crate::control::ask::{AskId, Choice};
use crate::notify::Occasion;
use crate::plugin::{ActionId, PageId, SectionId};
use crate::settings::{Density, Granularity, PrimaryInfo, StatusMarks, Subtitle};
use crate::tab::{PaneId, TabAction, TabId};

/// Everything the header dispatches.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum WorkspaceAction {
    /// Something happened to the strip. Applied by `TabStrip::apply`.
    Tab(TabAction),
    /// Something happened in the options menu, or on the settings page, which
    /// writes the same options through the same path.
    Options(OptionsAction),
    /// Something happened to the settings page itself.
    Settings(SettingsAction),
    /// Something happened in the Themes panel.
    Theme(ThemeAction),
    /// Something happened in the Changes column.
    Changes(ChangesAction),
    /// The header was used as what it is: the window's title bar.
    Window(WindowAction),
    /// The question a close asks before it ends agents that are still
    /// working was answered. See [`closing`](super::closing).
    Ending(EndingAction),
    /// The card an agent's question is answered on was used. See
    /// [`answering`](super::answering).
    ///
    /// Typed, and only typed: none of it is a command, an answer or a name
    /// the host knows, so no binding, palette row, `--action`, plugin or
    /// socket can say it. What can is a press on the card itself.
    Asking(AskAction),
    /// Something happened to the context menu a tab's secondary press opens.
    TabMenu(TabMenuAction),
    /// Something happened in the worktree menu, which is one entry of that one.
    Worktree(WorktreeAction),
    /// Something happened in the menu a block opens, which is about that
    /// block.
    Block(BlockAction),
    /// The pointer entered a row, or left it.
    ///
    /// Carried as an action rather than written directly, because a hover
    /// handler runs while the element tree is being walked and holds no
    /// `&mut Workspace`. It names the row in both directions on purpose: an
    /// enter and a leave dispatched in one pass — the pointer crossing from one
    /// row to the next — then settle on the row the pointer is actually over,
    /// whichever order they arrive in.
    HoverRow {
        /// The row the pointer crossed.
        pane: PaneId,
        /// Whether it arrived, rather than left.
        entered: bool,
    },
    /// Draw the tabs panel this wide: its edge dragged, or double-clicked
    /// back to the default. `save` is the end of the gesture, and the one
    /// step of it written to the settings file.
    ResizeTabsPanel {
        /// The width asked for, before the panel's limits.
        width: f32,
        /// Whether to write it down.
        save: bool,
    },
    /// Open the pull request a row links to, in the browser.
    ///
    /// The row's chip, pressed. It names the pane whose chip it is rather
    /// than going through the menu's target, because the chip is on a row and
    /// the row is the pane — the same reason the close button names its own.
    OpenPullRequest(PaneId),
    /// Let go of what is selected in a pane's output.
    ///
    /// Carried as an action for a reason the grid could not solve on its own.
    /// A pane's grid and the field under it are siblings, and a `Flex` hands
    /// the same keystroke to both of them — the grid first. Both route it
    /// through [`crate::input_keys::route`], and both ask the same question to
    /// do it: is anything selected in the output? A grid that released the
    /// selection while it copied would answer the field's question differently
    /// from its own a moment later, and the field would then take `ctrl-c` for
    /// the interrupt it is with nothing selected and throw away the
    /// half-written command line with it.
    ///
    /// Actions are applied once the whole tree has seen the event, so the two
    /// elements route against the same answer and the release lands after both
    /// of them. **Nothing may change what is selected in the output while a
    /// keystroke is being dispatched.**
    ReleaseSelection(PaneId),
    /// Paste PRIMARY into a pane, for a middle press on it that the program
    /// in it did not take.
    ///
    /// An action because the press cannot do it where it lands: reading
    /// PRIMARY is a question to whichever program holds it, answered whenever
    /// that program gets round to it, and the element that saw the press has
    /// no way to wait off the thread that draws. The workspace does. See
    /// [`crate::clipboard`].
    PastePrimary(PaneId),
    /// Look for the file a path under the pointer in a pane's output names,
    /// so that it underlines if there is one.
    ///
    /// An action rather than a call, for the reason `Complete` is one: the
    /// element that found the path holds no executor, and the look is a
    /// `stat`, which must not run on the thread that draws. The path itself
    /// is waiting in the pane's link state, because this enum is `Copy`. See
    /// [`crate::pane_link`].
    LookForPath(PaneId),
    /// Open the file a chord-click on a path in a pane's output landed on,
    /// which is waiting in the pane's link state: in the editor at its line,
    /// or with the platform's handler. See `Workspace::open_path`.
    OpenPath(PaneId),
    /// Something happened to the search box above the tabs.
    Search(SearchAction),
    /// Something happened to the find bar over a pane's output.
    Find {
        /// Which pane's bar. A pane, not "the focused one", because a button
        /// on the bar names the pane it is drawn over and the answer must not
        /// depend on which pane the keyboard was in when it was clicked.
        pane: PaneId,
        /// What happened to it.
        action: FindAction,
    },
    /// Show one section of the sidebar, or `None` for the tab list.
    ///
    /// The sections come from a slot, so this carries a
    /// [`SectionId`] — interned, because the enum is
    /// `Copy` and a section is named by an `owner/entry` string.
    ShowSection(Option<SectionId>),
    /// Run a named action, which is what every plugin's is.
    ///
    /// Carried as an id rather than an [`ActionName`](crate::plugin::ActionName)
    /// because this enum is `Copy` and a name is a `String`; the host resolves
    /// one to the other. See [`ActionId`].
    Run(ActionId),
    /// Run a named action *about* something: a row of a list, a plugin on a
    /// card.
    ///
    /// The same dispatch as [`Run`](Self::Run), with one thing said first.
    /// An action takes no argument — a chord has nothing to say — and what a
    /// pressed row has to say is left with the host for the handler to take,
    /// which is what `Host::say` is. This is that gesture as an action, so
    /// that a button on a card can carry it the way it carries every other
    /// one: through `Command`, with no second way for a control to learn to
    /// be clicked. The subject is interned, because the enum is `Copy` and a
    /// plugin's id is a `String`. See [`Subject`].
    RunAbout(ActionId, Subject),
    /// Run a named action because the panel it takes down was dismissed: a
    /// press outside a plugin's panel, which is a press of nothing the plugin
    /// drew.
    ///
    /// The same dispatch as [`Run`](Self::Run), and the plugin is told the
    /// same way, by its action running — but as a dismissal, which is not a
    /// gesture: what the action asks for is asked on nobody's behalf. See
    /// [`Host::is_a_dismissal`](crate::plugin::Host::is_a_dismissal).
    Dismiss(ActionId),
    /// The first half of a chord sequence was pressed, and the window is
    /// waiting for the rest of it.
    ///
    /// Nothing happens; the point of the action is that *something* is
    /// returned, because a keystroke the window has no action for goes on to
    /// the element under it and from there to the shell. A person spelling
    /// `ctrl+k ctrl+s` must not have the `ctrl+k` typed into their command
    /// line while they reach for the second half. See
    /// [`crate::keybindings`].
    Chord,
    /// Bring back what was closed most recently: a tab, a group or a pane.
    /// See `Workspace::reopen_closed_tab`.
    ReopenClosedTab,
    /// Ask this pane's shell what the word before the caret could become.
    ///
    /// An action rather than a call, for the reason `ReleaseSelection` is one:
    /// the element that saw Tab holds the field but not the terminal *model*,
    /// and it is the model that knows where this session's scratch directory
    /// is. See [`crate::completion`].
    Complete(PaneId),
    /// Send the resume lines a restore left in the composers, where nobody
    /// has touched them. See `Workspace::resume_every_agent`.
    ResumeAgents,
    /// One of the two buttons on the line that says the last run crashed.
    CrashNote(CrashNoteAction),
    /// Take down the line that says another window keeps the session. See
    /// `session_note`.
    DismissSessionNote,
    /// Open another window, in the focused pane's directory. See
    /// [`crate::new_window`].
    NewWindow,
}

/// What the line under the header that reports a crash can be asked.
///
/// Both mark the report seen, so the next window does not mention it again;
/// only one of them takes the line down, because a person who pressed Show
/// may well want to press it a second time. See `crash_note`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CrashNoteAction {
    /// Open the folder the report is in.
    Show,
    /// Take the line down.
    Dismiss,
}

/// Something an action is about, as something `Copy`.
///
/// The same trick [`SectionId`] plays: the
/// workspace keeps every subject ever handed out, in order, and this is the
/// index. Interned once per distinct text and never forgotten, which is what
/// makes it safe to carry across frames — a card drawn on Tuesday still says
/// the same plugin on Wednesday.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Subject(pub(super) usize);

/// What the search box above the tabs does.
///
/// Three, and the shape of them is the whole difference between this box and
/// the settings rail's. That one is the only thing on its screen that takes a
/// key, so it needs no way to be left; this one shares its screen with a
/// shell, so two of the three are ways out of it — and both of them empty the
/// box on the way, because a filter left in force over the list a person
/// navigates by is a panel that has quietly lost most of its tabs.
///
/// See [`search`](super::tabs_panel::search).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SearchAction {
    /// Put the keyboard in the box: a press on it, or the chord.
    Focus,
    /// Empty it and hand the keyboard back to the pane. Escape.
    Dismiss,
    /// Select the top match, then dismiss. Enter.
    Accept,
}

impl From<SearchAction> for WorkspaceAction {
    fn from(action: SearchAction) -> Self {
        Self::Search(action)
    }
}

/// What a keystroke or a press does to a pane's find bar.
///
/// The shape of the search box's actions, one member longer: this box shares
/// its screen with a shell too, so [`Self::Close`] is a way out that empties
/// nothing — a query kept is a search a person comes back to — and the extra
/// member is the one thing the tab search has no equivalent of, stepping
/// between the several matches a query in a screenful of output turns up.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FindAction {
    /// Open the bar and put the keyboard in it. The chord, and a press on a
    /// bar that is already open.
    Open,
    /// Take the bar down and give the keyboard back to the shell. Escape.
    Close,
    /// Go to the next match, or the previous one. Enter and Shift-Enter, and
    /// the two buttons on the bar.
    Step {
        /// Forwards, rather than back.
        forward: bool,
    },
    /// Flip whether the search tells capitals apart. The `Aa` switch, and
    /// `alt-c` (`cmd-alt-c` on macOS) while the bar has the keyboard.
    ToggleCase,
    /// Flip whether the query is read as a regular expression. The `.*`
    /// switch, and `alt-r` (`cmd-alt-r` on macOS).
    ToggleRegex,
    /// Stop filtering a block and go back to finding across every one.
    StopFiltering,
    /// A keystroke changed the query. The list is searched as it is drawn and
    /// needs no word of it; a grid is searched off the thread that draws, and
    /// this is what starts that search.
    Edited,
}

/// What the header does as a title bar.
///
/// A window is not a view, so none of these ends in the workspace's own state:
/// they are forwarded to
/// [`WindowControls`](crate::window_controls::WindowControls) and the answer
/// comes back as a window that has moved. They are actions all the same, for
/// the reason every other control's gesture is one — a handler runs while the
/// element tree is being walked and holds no `&mut Workspace` — and because it
/// is the only way a test with no window can watch a press turn into a drag.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WindowAction {
    /// Pick the window up and move it with the pointer.
    Drag,
    /// Fill the work area, or go back to the size before that.
    ToggleMaximized,
    /// Put the window wherever this desktop keeps minimised ones.
    Minimize,
    /// Close it, which for a one-window application is to quit — asking
    /// first while anything in it is still working. See
    /// [`closing`](super::closing).
    Close,
    /// Quit without asking, whatever is still working.
    ///
    /// "End all agents and quit": the answer to the question [`Self::Close`]
    /// asks, given before it is asked, for a person who already knows.
    Quit,
}

impl From<WindowAction> for WorkspaceAction {
    fn from(action: WindowAction) -> Self {
        Self::Window(action)
    }
}

/// What the question a close asks before it ends working agents was told.
///
/// Two answers, a move between them and a key held back, and the question
/// itself is not one of them: it opens from the close that asked —
/// [`WindowAction::Close`], or a tab, pane or group closing — and never from
/// an action of its own, so there is no way to put it up with nothing to ask
/// about. See [`closing`](super::closing).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EndingAction {
    /// Leave everything running and take the question down. Its Cancel,
    /// Escape, a press anywhere off it, and Enter or Space while the keyboard
    /// is on Cancel.
    Cancel,
    /// End them, and go on with the close that asked.
    End,
    /// Put the keyboard on one of the two buttons, so that Enter and Space
    /// press it. Tab and the arrow keys.
    Choose(EndingButton),
}

/// One of the two buttons on the question a close asks.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum EndingButton {
    /// The one that ends them and goes on with the close.
    End,
    /// The one that leaves everything running, which is where the keyboard
    /// starts.
    #[default]
    Cancel,
}

impl EndingButton {
    /// The other one.
    pub fn other(self) -> Self {
        match self {
            Self::End => Self::Cancel,
            Self::Cancel => Self::End,
        }
    }
}

impl From<EndingAction> for WorkspaceAction {
    fn from(action: EndingAction) -> Self {
        Self::Ending(action)
    }
}

/// What the card an agent's question is answered on was told.
///
/// The card opens from a gesture — the palette's "Answer waiting agent", the
/// header's "to answer", a row menu's "Answer…", a row of the list of every
/// question the window holds — and never from a question arriving. An
/// answer and a move
/// to the agent's tab carry the question they were given about, its number
/// and its digest, so that the one place they are carried out can refuse a
/// press about anything else. See [`answering`](super::answering).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AskAction {
    /// Put the keyboard on one of the card's buttons. Tab and the arrows.
    Choose(AskButton),
    /// Nothing: a key that would have moved the keyboard or pressed a button
    /// that waits, typed before the keyboard had been still long enough, or a
    /// key the card has no use for. Taken, so that it reaches nothing under
    /// the card.
    TooSoon,
    /// Take the card down and answer nothing. Its Not now, Escape, a press
    /// off it, and Enter or Space while the keyboard is on Not now. A card
    /// opened from the list goes back to the list, and the list closes.
    NotNow,
    /// The command on the card was scrolled.
    Scrolled,
    /// Show the card's command as written — every character that is not
    /// ASCII written out — or as drawn again. Answers nothing.
    AsWritten,
    /// Keep every key from whatever has the keyboard until it has been still
    /// for a second, as after the card closes. What the header's "N waiting"
    /// press does once it has focused the next waiting pane: the agent there
    /// may have its dialog up with Yes as its default, and the Enter pressed
    /// next was meant for the list the press missed.
    HoldKeys,
    /// Put the list's keyboard on the row of this question: Up and Down, on
    /// the list of every question the window holds.
    Pick(AskId),
    /// Open the card about this question, from its row of the list: the
    /// row's Enter or press, and all a row can do. It answers nothing, and
    /// the card it opens waits, as every card does, before anything on it can.
    Open(AskId),
    /// Go to the tab the question was asked in, and take the card down.
    GoTo {
        /// The question the card was up on.
        ask: AskId,
        /// Its digest, as the card read it.
        digest: [u8; 32],
        /// What pressed it.
        by: Pressed,
    },
    /// Answer the question.
    Answer {
        /// The question the card was up on.
        ask: AskId,
        /// Its digest, as the card read it.
        digest: [u8; 32],
        /// Allow once, or deny.
        decision: Choice,
        /// What pressed it.
        by: Pressed,
    },
}

/// What pressed one of the card's buttons, which is which of its two gates
/// the press had to pass.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Pressed {
    /// Enter or Space, once the keyboard had been still.
    Keys,
    /// The pointer, once the buttons had been live.
    Pointer,
}

/// One of the buttons on the card an agent's question is answered on.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum AskButton {
    /// Answer nothing and take the card down: where the keyboard starts,
    /// and the button drawn filled. "Close" on a card whose question ended.
    #[default]
    NotNow,
    /// Let it run, this once.
    Allow,
    /// Do not let it run.
    Deny,
    /// Go to the agent's tab.
    GoTo,
    /// Show the command as written, or as drawn: on a command with text in
    /// it that is not ASCII, the first the keyboard can stand on.
    AsWritten,
}

impl From<AskAction> for WorkspaceAction {
    fn from(action: AskAction) -> Self {
        Self::Asking(action)
    }
}

/// What the context menu a tab's secondary press opens does.
///
/// Two, and there is deliberately nothing else in here. Every *entry* of that
/// menu is a named action belonging to whichever plugin contributed it, which
/// is what stops this enum growing an arm every time somebody adds a row — the
/// arrangement `WorkspaceAction::Run` exists for. What is left is the menu
/// itself: it is up, or it is not.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TabMenuAction {
    /// Open it on this tab, over this row. A secondary press on a row.
    ///
    /// The pane as well as the tab, because a row under `Panes` granularity
    /// stands for a pane and half the entries are about that pane rather than
    /// about its tab. Pressing on the row whose menu is already up closes it,
    /// which is what anything opened by being pressed does.
    Open {
        /// The tab the row belongs to.
        tab: TabId,
        /// The pane the row draws.
        pane: PaneId,
    },
    /// Take it down, and any submenu with it. What a press outside it sends.
    Close,
    /// Step the keyboard's row through the menu by this many places.
    ///
    /// The menu is a list of things to do, so it can be walked — and it is the
    /// entries themselves rather than this enum that say what each one does,
    /// which is why running one is [`Self::RunSelected`] and not an arm per
    /// row. See the doc on this enum.
    MoveSelection(isize),
    /// Do what pressing the row the keyboard is on would have done.
    RunSelected,
    /// Show, or stop showing, why the row's dot is what it is.
    ///
    /// A toggle rather than an open and a close, for the reason "Pin tab"
    /// is one action: the entry that opens it is the entry that closes it,
    /// and Escape reaches it only while it is up.
    ToggleExplanation,
}

impl From<TabMenuAction> for WorkspaceAction {
    fn from(action: TabMenuAction) -> Self {
        Self::TabMenu(action)
    }
}

/// What the menu on a tab does.
///
/// A worktree is named by **its index in the list the menu is showing** rather
/// than by its path, and that is not laziness. This enum is `Copy` — a
/// `WorkspaceAction` is compared by value in a dozen places — and a `PathBuf`
/// would end that. The index is sound because the list is not live: it is read
/// once, when the menu opens, and while the menu is up its own modal underlay
/// is the only thing that can be clicked.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WorktreeAction {
    /// Open the menu on this tab. What the active tab's own row dispatches.
    OpenMenu(TabId),
    /// Take it down. What a press outside it sends.
    CloseMenu,
    /// Show the worktree at this index: bring forward the tab already in it,
    /// or open one there.
    Show(usize),
    /// Begin making one.
    StartCreating,
    /// Make it, from what has been typed into the branch field, starting where
    /// the creator's pick says.
    Create,
    /// Start the new branch from the place at this index of the creator's
    /// list — an index for the reason a worktree is named by one. What a
    /// press on one of its rows dispatches.
    PickBase(usize),
    /// Step the creator's place to start from by this many rows, clamped at
    /// both ends: the arrows, while the name field keeps every other key.
    MoveBase(isize),
    /// Ask about removing the worktree at this index.
    AskRemove(usize),
    /// Remove it. `force` is the second answer, offered only once git has
    /// refused the first over work that is in there.
    Remove {
        /// Whether to delete a checkout with local work in it.
        force: bool,
    },
    /// Ask about removing every checkout that is free: not the main one, not
    /// locked by anybody but Crook, and nothing in the window working in it.
    AskTidy,
    /// Ask about removing every free checkout whose branch is proved to have
    /// landed on the repository's base — the same question as
    /// [`Self::AskTidy`], about fewer checkouts.
    AskTidyLanded,
    /// Remove those of them git lets go without being forced, and leave the
    /// rest standing. There is no second question: this one never forces.
    Tidy,
    /// Ask about deleting the branches proved to have landed on the base that
    /// no checkout has checked out: the first six of them (the menu's
    /// `NAMED`), each named with what proved it, and the rest counted and
    /// asked about by the next question, once these have gone.
    AskDeleteLanded,
    /// Delete the branches that question named, and none of the ones it only
    /// counted: each is proved again first, and kept if it has moved.
    DeleteLanded,
    /// Ask about finishing the task in the checkout this pane is in: close
    /// what is working there, remove the checkout, and delete its branch if
    /// its work is proved to have landed — or keep it, and say so.
    ///
    /// `discard` asks about Discard instead, which deletes the branch whether
    /// or not it has landed and throws away what is loose in the checkout,
    /// and so asks a second question naming everything that goes.
    AskFinish {
        /// The pane whose row the menu was opened on.
        pane: PaneId,
        /// Discard, rather than Finish.
        discard: bool,
    },
    /// Do what Finish's question said.
    Finish,
    /// Go from Discard's first question to its second, which looks at the
    /// checkout again and names the commits and files that go.
    ReviewDiscard,
    /// Do what Discard's second question said.
    Discard,
    /// Open, in the file manager, the directory a removal left files in that
    /// git could not delete, while the list is saying so.
    ShowLeftBehind,
    /// Make the creator's checkout on the branch its name already belongs
    /// to, while the creator is saying the name is taken by a branch nobody
    /// has checked out.
    CheckOutExisting,
    /// Back to the list, from the creator or from the confirmation.
    Cancel,
    /// Step the keyboard's row through the list by this many places.
    ///
    /// The list is the one mode of this menu with more than one thing to aim
    /// at, so it is the one mode that needs a way to aim. Clamped at both
    /// ends, and landing on one of them from nothing.
    MoveSelection(isize),
    /// Open the checkout the keyboard is standing on, or offer to remove it.
    ///
    /// Two variants rather than [`Self::Show`] and [`Self::AskRemove`] with an
    /// index, because the index a key means is the menu's own selection and
    /// nothing outside the menu knows it.
    ShowSelected,
    /// Ask about removing the one the keyboard is standing on.
    AskRemoveSelected,
    /// Open the menu on this tab and go straight into the creator, with the
    /// first agent found already picked and the keyboard in the prompt: what
    /// "New task…" in the palette dispatches.
    ///
    /// Straight in once the repository has been read, which is what the
    /// creator is made from; until then the menu says it is reading. Not at
    /// all over a menu already up on that tab that is waiting on git or
    /// asking a question of its own: that face is somebody's, and the answer
    /// it is waiting for would land on a creator that did not ask for it.
    NewTask(TabId),
    /// Start the agent at this index of the creator's list in the new
    /// checkout — `0` is "Shell only", which starts nothing. What a press on
    /// one of its rows dispatches.
    PickAgent(usize),
    /// Step the creator's agent by this many rows, "Shell only" included and
    /// clamped at both ends: the arrows, while the agents have the keyboard.
    MoveAgent(isize),
    /// Give the keyboard to one half of the creator: what a press on one of
    /// its fields dispatches.
    Focus(CreatorField),
    /// Give the keyboard to the creator's other half: Tab.
    SwitchField,
    /// The prompt was typed into, so a branch name nobody has typed follows
    /// it.
    PromptEdited,
    /// Make it, and run the agent's line in the new tab rather than leaving it
    /// in the composer. The Start button, and only the button: no key is
    /// bound to it, so a line runs only because somebody pressed for it.
    Start,
}

/// Which half of the worktree creator has the keyboard.
///
/// Each half is a field and a list that go together, though not the same way
/// up: the name has the places to start from under it, and the agents have the
/// prompt under them, since it is what the picked one is asked. The arrows
/// walk the list while the letters go to the field. The agents' half has a
/// field only while a prompt is asked for, and it is a stop of its own without
/// one: otherwise the only way from "Shell only" to an agent would be the
/// pointer.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum CreatorField {
    /// The branch name and the places to start from. The one it opens in.
    #[default]
    Branch,
    /// The agents, and what the picked one is asked to do.
    Agent,
}

/// What the menu on a block does.
///
/// Every entry but the two that open and close it acts on **the block the menu
/// is up on**, which is why none of them names one. The alternative — a block
/// id in every variant — would say that an entry could be run against a block
/// nothing is showing a menu for, and there is no gesture that does that: a
/// menu is opened from a block's own dots and is taken down by anything else
/// that happens in the window.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlockAction {
    /// Open the menu on this block of this pane's list.
    OpenMenu {
        /// Whose list it is.
        pane: PaneId,
        /// Which block of it.
        block: BlockId,
    },
    /// Take it down. What a press outside it sends, and Escape.
    CloseMenu,
    /// Put one of the block's facts on the clipboard.
    Copy(BlockPart),
    /// Bring one of the block's own edges to the edge of the pane.
    ScrollTo(BlockEdge),
    /// Put the block's command line back in the composer, unsent.
    Rerun,
    /// Bookmark the block, or take its bookmark off.
    ToggleBookmark,
    /// Open the find bar filtering this block's output to the lines that
    /// hold its query. The menu's row, and `filter-block`.
    FilterOutput,
    /// Bring a block's first line to the top of its pane's list. What a press
    /// on the sticky header over a block does.
    RevealTop {
        /// Whose list.
        pane: PaneId,
        /// Which block of it — a finished one or the open one.
        block: BlockId,
    },
    /// Select the next bookmarked block of a pane's list, older or newer, and
    /// bring it into view.
    JumpToBookmark {
        /// Whose list.
        pane: PaneId,
        /// Towards the oldest output, rather than the prompt.
        older: bool,
    },
    /// Step the keyboard's block selection one older, towards the top of the
    /// list — or onto the last block from the prompt. Names a pane because,
    /// unlike the menu's entries, it is reached from a chord over whichever
    /// pane has the keyboard rather than from a block's own dots.
    SelectUp(PaneId),
    /// Step it one newer, towards the prompt, and off the last block back to
    /// the prompt itself.
    SelectDown(PaneId),
    /// Let go of the block selection, back to composing at the prompt.
    ClearSelection(PaneId),
    /// Copy the selected block, the way its own copy control would.
    CopySelection(PaneId),
    /// Scroll a pane's output by a screenful.
    ///
    /// Names a pane for the reason [`Self::SelectUp`] does: it is reached from
    /// a chord over whichever pane has the keyboard rather than from a block's
    /// own dots, and the action is applied once the whole tree has seen the
    /// keystroke.
    Page {
        /// Whose output.
        pane: PaneId,
        /// Towards the newest output, rather than the oldest.
        down: bool,
    },
    /// Take a pane's output to one end of everything it holds.
    ScrollToEnd {
        /// Whose output.
        pane: PaneId,
        /// The newest output, rather than the oldest.
        bottom: bool,
    },
    /// Drop every finished block of a pane, and its scrollback, keeping the
    /// open one. What `clear-blocks` sends for the focused pane, and what a
    /// composer's Ctrl-L sends for the pane it is under.
    Clear(PaneId),
}

/// Which of a block's facts an entry copies.
///
/// Warp's list, minus the ones Crook has nothing behind: there is no session to
/// share and no workflow to save one as. What is left is what the block itself
/// knows, and each of them is a thing somebody would otherwise select with the
/// pointer and hope they had not caught the prompt with it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlockPart {
    /// The prompt, the command and everything it printed: what the copy
    /// square beside the menu takes.
    Whole,
    /// The command line alone.
    Command,
    /// What the command printed, without the prompt or the line it was typed
    /// on. Only a block whose shell reported the `C` mark has one.
    Output,
    /// Where the shell was when the block opened.
    Directory,
    /// The branch that directory was on when the menu opened.
    Branch,
}

/// Which edge of a block an entry brings into view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BlockEdge {
    /// Its first row, at the top of the pane.
    Top,
    /// Its last row, at the bottom of the pane.
    Bottom,
}

impl From<BlockAction> for WorkspaceAction {
    fn from(action: BlockAction) -> Self {
        Self::Block(action)
    }
}

impl From<TabAction> for WorkspaceAction {
    fn from(action: TabAction) -> Self {
        Self::Tab(action)
    }
}

impl From<OptionsAction> for WorkspaceAction {
    fn from(action: OptionsAction) -> Self {
        Self::Options(action)
    }
}

impl From<SettingsAction> for WorkspaceAction {
    fn from(action: SettingsAction) -> Self {
        Self::Settings(action)
    }
}

impl From<WorktreeAction> for WorkspaceAction {
    fn from(action: WorktreeAction) -> Self {
        Self::Worktree(action)
    }
}

impl From<ThemeAction> for WorkspaceAction {
    fn from(action: ThemeAction) -> Self {
        Self::Theme(action)
    }
}

/// What the Themes panel does.
///
/// Its own vocabulary rather than more [`SettingsAction`] variants, because
/// the panel is not the settings page: it opens beside a running shell, it
/// outlives the page being closed, and its keyboard belongs to it while it is
/// up. What the two share is the *write* path — both end at
/// `Workspace::set_theme` — which is where sharing matters.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ThemeAction {
    /// Show the panel, or bring it back to its list if it is already showing.
    OpenPanel,
    /// Take it down. What the × sends, and Escape.
    ClosePanel,
    /// Apply and remember the theme at this index of the workspace's list.
    Choose(usize),
    /// Move the keyboard's selection by this many rows, and apply what it
    /// lands on.
    ///
    /// Warp's arrow keys do exactly this: they move *and* choose, so browsing
    /// with the keyboard is browsing the real thing rather than a list of
    /// names.
    MoveSelection(isize),
    /// Start making a theme from the one in force.
    StartCreating,
    /// Put back the theme that was in force, and go back to the list.
    CancelCreating,
    /// Use this candidate as the draft's background.
    PickBackground(usize),
    /// Write the draft into the themes folder and choose it.
    Create,
}

/// What the Changes column can be asked, from inside it.
///
/// Showing and hiding it are not here: those are `crook/changes/toggle`, a
/// named command, so the palette and a tab's menu reach it the same way. What
/// is here is what its own rows and buttons do, and each is about a file by
/// its place in the list the column is showing.
///
/// No variant writes anything into the repository. There is no stage, no
/// revert and no edit, because the tree being looked at is one an agent is
/// working in, and a write from here would race whatever the agent is in the
/// middle of writing. Changing the work is the agent's job, or the editor's —
/// which is what the comments are for: they are how "change this" reaches
/// the agent, and [`Self::Send`] is the only thing here that writes anywhere
/// but the clipboard, into the agent's prompt and never past it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ChangesAction {
    /// Take it down. What the × sends.
    Close,
    /// Read the repository again now, rather than at the next cycle of the
    /// git facts.
    Refresh,
    /// Show this file's hunks under it, or stop showing them.
    ToggleFile(usize),
    /// Open this file in `$VISUAL` or `$EDITOR`, at its first changed line.
    OpenFile(usize),
    /// Copy this file's path, from the top of the repository.
    CopyPath(usize),
    /// Copy this file's diff, as a patch.
    CopyDiff(usize),
    /// Open the field a comment is typed in, under line `line` of the file
    /// at `file`'s hunks, with the keyboard in it.
    Comment {
        /// The file, by its place in the list.
        file: usize,
        /// The line, by its place in the file's hunks.
        line: usize,
    },
    /// Put the keyboard back in the comment field. What a press on it sends.
    FocusComment,
    /// Keep what was typed as a comment, and take the field down. Enter.
    AddComment,
    /// Take the field down, and what was typed with it. Escape.
    CancelComment,
    /// Take this comment away, by its id. Its ×.
    RemoveComment(u64),
    /// Paste the review into the tab's agent, without pressing Enter, and
    /// put the keyboard there so the person can read it and send it.
    Send,
    /// Put the review on the clipboard, for an agent somewhere else.
    CopyReview,
    /// Take away what the review last said.
    DismissNote,
    /// Put the keyboard in the column, on its first control, opening the
    /// column first if it is shut. What `crook/changes/focus` sends.
    TakeKeys,
    /// A key the column took while the keyboard is in it: a step between its
    /// controls, a press of the one the keyboard is on, or Escape, which
    /// gives the keyboard back. See the column's module.
    Key(crate::workspace::settings_page::focus::Key),
}

/// What the settings page does that is not writing an option.
///
/// The split is deliberate and it is the page's whole design: every control
/// that changes a tab option dispatches the [`OptionsAction`] the tab options
/// menu already dispatches, so the two surfaces cannot drift apart. What is
/// left is this — and none of it is "open" or "close": the settings are a
/// section of the sidebar, so showing them is [`WorkspaceAction::ShowSection`]
/// and leaving them is showing another one.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SettingsAction {
    /// Show a different page of the settings in the section already holding
    /// them.
    Select(PageId),
    /// Move the keyboard to one of the fields on the page, or back to the
    /// rail's search box.
    ///
    /// By index rather than by name, because this enum is `Copy`; see
    /// [`Workspace::field`](crate::workspace::Workspace::field).
    FocusField(Option<usize>),
    /// A key the page's keyboard handling took: a step between the search
    /// box, the rail and the controls, or a press of the control it is on.
    ///
    /// The key rather than what it does, because what it does is read off the
    /// controls the last frame drew; see
    /// [`settings_page::focus`](crate::workspace::settings_page::focus).
    Key(crate::workspace::settings_page::focus::Key),
    /// The settings' search box was edited: typed into from wherever the
    /// keyboard was on the page, which puts it back in the box.
    SearchEdited,
    /// Put every tab option back to the value a fresh install opens with.
    ResetTabOptions,
    /// Set the terminal's type size, in logical pixels.
    ///
    /// A size rather than a step, so that the zoom chords, the settings page's
    /// buttons and its reset all send the same action. Whoever sends it has
    /// already asked [`GeneralOptions`](crate::settings::GeneralOptions) what
    /// the next size is, which is the one place the bounds are applied.
    SetFontSize(f32),
    /// "Follow the desktop": whether the theme tracks the system's light or
    /// dark setting.
    ToggleFollowSystemTheme,
    /// "Bring the tabs back": whether a window opens holding the tabs the last
    /// one had.
    ToggleRestoreSession,
    /// "Open at login": whether the system opens Crook when the person logs
    /// in.
    ToggleOpenAtLogin,
    /// "Default terminal": makes Crook the terminal the system opens.
    MakeDefaultTerminal,
    /// "Start a login shell": whether a pane's shell reads the startup files
    /// that only a login shell reads.
    ToggleLoginShell,
    /// "Audible bell": whether a bell plays the system's alert sound.
    ToggleAudibleBell,
    /// "Middle-click pastes the selection": whether a selection becomes
    /// PRIMARY and a middle click in a pane pastes it. Linux's only.
    ToggleMiddleClickPaste,
    /// "Tab key": whether Tab completes the word or takes the suggestion.
    SetTabKey(crate::settings::TabKey),
    /// "Option as Meta": which Option key a program on a Mac reads as Meta.
    SetOptionAsMeta(crate::settings::OptionAsMeta),
    /// "Motion": whether running marks breathe and the caret blinks, or the
    /// window keeps still, or does as the desktop says.
    SetMotion(crate::settings::Motion),
    /// "Show the tabs panel": whether the column of tabs is drawn at all.
    ///
    /// Here beside the other switches on the general options because that is
    /// where the answer is kept, and a chord sends it as well as the page —
    /// the same arrangement [`Self::SetFontSize`] has with the zoom chords.
    ToggleTabsPanel,
    /// Puts the tabs away again after they were brought up over the work of
    /// a window too narrow to dock them: Escape, or a press beside them.
    ///
    /// Beside [`Self::ToggleTabsPanel`] because it is the other half of the
    /// same press, though it changes no setting — see
    /// [`Workspace::tabs_panel_folds`](super::view::Workspace::tabs_panel_folds).
    CloseTabsDrawer,
    /// "Ask before ending working agents": whether a close that would end
    /// something still working asks first.
    ToggleAskBeforeEnding,
    /// "Let agents ask in Crook": whether the window takes the questions
    /// agents' permission hooks hand it.
    ToggleAgentsAsk,
    /// "Offer to connect agents": whether the window offers, under its
    /// header, to connect an agent it sees at work with no plugin reporting.
    ToggleConnectHints,
    /// One of the Notifications page's switches: whether this occasion posts
    /// a desktop notification while the window is behind another.
    ToggleNotification(Occasion),
    /// Start recording a chord for this command, on the Keyboard Shortcuts
    /// page.
    ///
    /// The command is carried as an [`ActionId`] for the reason
    /// [`WorkspaceAction::Run`] carries one: this enum is `Copy` and a name is
    /// a `String`.
    ///
    /// While a recording is up the keyboard belongs to it — see
    /// [`Workspace::action_for`](crate::workspace::Workspace::action_for) —
    /// which is what lets a chord a pane would otherwise eat be recorded at
    /// all.
    RecordBinding(ActionId),
    /// A chord went into the recording.
    ///
    /// Nothing is carried: the keystroke was written down where it was seen,
    /// exactly as a half-typed chord sequence is. What the action is for is
    /// the repaint — the row is showing what has been pressed, and it has just
    /// changed.
    RecordedKey,
    /// Keep what has been recorded, and write it to the keybindings file.
    KeepBinding,
    /// Throw away what has been recorded and leave the binding as it was.
    StopRecording,
    /// Take every chord away from this command, giving the keys back to the
    /// pane.
    UnbindCommand(ActionId),
    /// Put this command back to the chord this build ships with.
    ResetBinding(ActionId),
    /// Open a folded paragraph on the page, or close an open one.
    ///
    /// By a hash of its words, for the reason [`Self::FocusField`] carries an
    /// index: this enum is `Copy`. See
    /// [`settings_page::prose`](crate::workspace::settings_page::prose).
    ToggleProse(u64),
    /// Put a command or a path the page shows on the clipboard, named the
    /// same way.
    CopyText(u64),
}

/// What the options menu writes.
///
/// One variant per control, exactly as Warp has one `WorkspaceAction` variant
/// per control. Collapsing the four check-list rows into one renderer is what a
/// pre-built action buys: Warp needs four byte-identical row functions only
/// because each closes over a different enum.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OptionsAction {
    /// Open the menu, or close it. A secondary press on the empty space around
    /// the tab list sends this, and so does the dismiss underlay; only one of
    /// the two can be reached at a time.
    TogglePopup,
    /// "View as".
    SetGranularity(Granularity),
    /// "Density".
    SetDensity(Density),
    /// "Pane title as".
    SetPrimaryInfo(PrimaryInfo),
    /// "Additional metadata".
    SetSubtitle(Subtitle),
    /// "Show: PR link".
    ToggleShowPrLink,
    /// "Show: Diff stats".
    ToggleShowDiffStats,
    /// "Show details on hover".
    ToggleShowDetailsOnHover,
    /// "Show tab numbers".
    ToggleShowTabNumbers,
    /// "Sort by recent activity".
    ToggleSortByActivity,
    /// "Status marks". The page's own: the menu has no row for it.
    SetStatusMarks(StatusMarks),
}
