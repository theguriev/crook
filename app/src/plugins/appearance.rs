//! The Appearance page: where the tabs are, what a row of them looks like,
//! and whether anything on screen moves on its own.
//!
//! Warp's Appearance page carries eleven categories; the two of them that
//! describe a tab strip are the two here, plus the text size and the theme,
//! and one Warp has no word for: whether the window keeps still.
//!
//! # Every control writes through the action the gear menu dispatches
//!
//! So the popup and the page cannot disagree about what an option means or
//! about when it is saved. The actions that are the page's own are the ones
//! the popup has no control for — and "Status marks" is one of those even
//! though it is a tab option: the popup is Warp's menu, and a row of it for a
//! choice Warp never offers would be a row a Warp user goes looking for in
//! the wrong place.

use crookui_core::prelude::*;

use crook_plugin::{ActionName, Manifest, PluginId, Tier};

use crate::plugin::{BuildError, Host, Plugin};
use crate::settings::{
    Density, FONT_SIZE_STEP, Granularity, Motion, PrimaryInfo, StatusMarks, TabOptions,
    resolve_subtitle, subtitle_options_for,
};
use crate::workspace::settings_page::search::Words;
use crate::workspace::settings_page::widgets::{self, Category, Entry, Segment};
use crate::workspace::settings_page::{keyed, named};
use crate::workspace::{
    OptionsAction, SettingsAction, ThemeAction, Workspace, WorkspaceAction, theme_preview,
};

/// The plugin that owns the Appearance page.
pub struct Appearance;

impl Plugin for Appearance {
    fn manifest(&self) -> &'static Manifest {
        manifest()
    }

    fn mark(&self) -> Option<Lucide> {
        Some(Lucide::Palette)
    }

    fn build(&mut self, host: &mut Host, _: &mut ViewContext<Workspace>) -> Result<(), BuildError> {
        // An action rather than an answer, as the About page's folder is:
        // opening a folder decides nothing.
        host.register_action(open_themes(), |_, _| {
            if let Some(folder) = crate::theme::user_themes_directory() {
                crate::browser::open_folder(&folder);
            }
        });
        host.add_settings_page("page", "Appearance", 0, |workspace, _| {
            appearance(workspace)
        });
        Ok(())
    }
}

/// `crook/appearance/open-themes`: the Themes folder row's Open button.
fn open_themes() -> ActionName {
    ActionName::parse("crook/appearance/open-themes").expect("a name built from a literal")
}

/// Built once and leaked; see `header::manifest`.
fn manifest() -> &'static Manifest {
    static MANIFEST: std::sync::OnceLock<Manifest> = std::sync::OnceLock::new();
    MANIFEST.get_or_init(|| Manifest {
        schema: Manifest::SCHEMA,
        id: PluginId::parse("crook/appearance").expect("a literal that parses"),
        name: "Appearance settings",
        description: "Where the tabs live, what a row says, the text size and the theme.",
        version: env!("CARGO_PKG_VERSION"),
        tier: Tier::Native,
        capabilities: &[],
    })
}

/// Where the tabs are and what a row of them looks like.
fn appearance(workspace: &Workspace) -> Vec<Category> {
    let options = workspace.options();
    let ui = workspace.fonts().ui;
    let state = workspace.settings_page();

    let granularity = widgets::row(
        Words::new("View as")
            .with_description("Whether one row stands for a single pane or for a whole tab.")
            .with_keywords(&["granularity", "split", "group", "one"]),
        true,
        widgets::segmented(
            vec![
                Segment {
                    label: "Panes",
                    selected: options.granularity == Granularity::Panes,
                    command: Some(OptionsAction::SetGranularity(Granularity::Panes).into()),
                    state: state.control(keyed("granularity", Granularity::Panes)),
                },
                Segment {
                    label: "Tabs",
                    selected: options.granularity == Granularity::Tabs,
                    command: Some(OptionsAction::SetGranularity(Granularity::Tabs).into()),
                    state: state.control(keyed("granularity", Granularity::Tabs)),
                },
            ],
            ui,
        ),
        ui,
    );

    let density = widgets::row(
        Words::new("Density")
            .with_description("How much of a row is text. Only an expanded row carries chips.")
            .with_keywords(&["compact", "expanded", "spacing", "height", "size", "small"]),
        true,
        widgets::segmented(
            vec![
                Segment {
                    label: "Compact",
                    selected: options.density == Density::Compact,
                    command: Some(OptionsAction::SetDensity(Density::Compact).into()),
                    state: state.control(keyed("density", Density::Compact)),
                },
                Segment {
                    label: "Expanded",
                    selected: options.density == Density::Expanded,
                    command: Some(OptionsAction::SetDensity(Density::Expanded).into()),
                    state: state.control(keyed("density", Density::Expanded)),
                },
            ],
            ui,
        ),
        ui,
    );

    let restore = widgets::row(
        Words::new("Bring the tabs back")
            .with_description(
                "Open with the tabs and splits the last window had, in their own directories.",
            )
            .with_keywords(&["session", "restore", "reopen", "startup", "remember"]),
        true,
        widgets::switch(
            workspace.general().restore_session,
            Some(SettingsAction::ToggleRestoreSession.into()),
            state.control(named("restore-session")),
        ),
        ui,
    );

    // Beside "Bring the tabs back": the other half of what happens when the
    // day starts. Under it, while the system refuses the last switch, why:
    // the switch has gone back to what is on disk, and says so.
    let login = widgets::row(
        Words::new("Open at login")
            .with_description(
                workspace
                    .login_item_refused()
                    .unwrap_or("Open Crook when you log in to this computer."),
            )
            .with_keywords(&["startup", "login", "boot", "autostart", "launch", "start"]),
        true,
        widgets::switch(
            workspace.general().open_at_login,
            Some(SettingsAction::ToggleOpenAtLogin.into()),
            state.control(named("open-at-login")),
        ),
        ui,
    );

    // Beside "Open at login": the other thing the system is told about
    // Crook. Only where the system can be told — not on Windows, nor from a
    // binary outside its bundle — and a fact rather than a button once it
    // has been, since there is nothing a second click would do.
    let default_terminal = workspace.default_terminal().map(|is_default| {
        widgets::row(
            Words::new("Default terminal")
                .with_description(if is_default {
                    "Crook is the terminal this computer opens."
                } else {
                    "Make Crook the terminal this computer opens scripts and launchers in."
                })
                .with_keywords(&[
                    "default",
                    "terminal",
                    "handler",
                    "xdg-terminal-exec",
                    "open",
                ]),
            true,
            widgets::text_button(
                if is_default {
                    "Default"
                } else {
                    "Make default"
                },
                (!is_default).then(|| SettingsAction::MakeDefaultTerminal.into()),
                state.control(named("default-terminal")),
                ui,
            ),
            ui,
        )
    });

    // Beside "Bring the tabs back", because the two are one pair of facts
    // about the window's life: what comes back when it opens, and what it
    // asks before it goes. The row says what counts as working, since that
    // is the thing a person turning it off needs to know they are giving up.
    let ask = widgets::row(
        Words::new("Ask before ending working agents")
            .with_description(
                "Closing the window, a tab or a pane asks first while an agent in it is running \
                 or waiting, or a command is.",
            )
            .with_keywords(&[
                "quit", "close", "confirm", "exit", "running", "warn", "agents", "question", "end",
                "kill",
            ]),
        true,
        widgets::switch(
            workspace.general().ask_before_ending_agents,
            Some(SettingsAction::ToggleAskBeforeEnding.into()),
            state.control(named("ask-before-ending")),
        ),
        ui,
    );

    // Beside the question a close asks, as the other thing the window asks a
    // person on an agent's behalf. Off, the window refuses every question
    // and each agent asks in its own tab alone, as before.
    let agents_ask = widgets::row(
        Words::new("Let agents ask in Crook")
            .with_description(
                "Claude Code's permission requests can be read whole and answered from Crook, \
                 with \u{201c}Answer waiting agent\u{201d} or the header\u{2019}s \u{201c}to answer\u{201d}, \
                 while its own dialog stays up in its tab. Needs Crook\u{2019}s plugin for Claude \
                 Code from v0.1.29 on, and this brings an older one up to date:",
            )
            .with_command("claude plugin update crook@crook")
            .with_keywords(&[
                "permission", "allow", "deny", "approve", "answer", "agents", "hook", "request",
                "claude",
            ]),
        true,
        widgets::switch(
            workspace.general().answer_agents_from_crook,
            Some(SettingsAction::ToggleAgentsAsk.into()),
            state.control(named("agents-ask")),
        ),
        ui,
    );

    // The one control on the page that is a way back: the panel's own menu
    // cannot offer it, since a hidden panel has no menu, and this page is
    // reachable by its chord with the column gone.
    let panel = widgets::row(
        Words::new("Show the tabs panel")
            .with_description(
                "The column of tabs down the left of the window. Off, the output has the whole width.",
            )
            .with_keywords(&["sidebar", "hide", "collapse", "toggle", "width", "panel"]),
        true,
        widgets::switch(
            workspace.general().show_tabs_panel,
            Some(SettingsAction::ToggleTabsPanel.into()),
            state.control(named("show-tabs-panel")),
        ),
        ui,
    );

    vec![
        widgets::category("Theme", theme_category(workspace)),
        widgets::category("Text", text_category(workspace)),
        widgets::category(
            "Tabs",
            [panel, granularity, density, restore, login]
                .into_iter()
                .chain(default_terminal)
                .chain([ask, agents_ask])
                .collect(),
        ),
        widgets::category("Rows", rows_category(workspace)),
        widgets::category("Motion", motion_category(workspace)),
    ]
}

/// The "Motion" category: whether anything in the window moves on its own.
///
/// A category of one row, because what it holds is about the whole window
/// rather than the tabs or the text — a running mark is in the panel and the
/// caret is in every field — and a person looking for it is looking for the
/// word their desktop's own switch is called by.
fn motion_category(workspace: &Workspace) -> Vec<Entry> {
    let ui = workspace.fonts().ui;
    let state = workspace.settings_page();
    let chosen = workspace.general().motion;

    vec![widgets::row(
        Words::new("Motion")
            .with_description(
                "Whether a running agent's mark breathes and the caret blinks. Reduced keeps \
                 both still; System does as the desktop's own reduce motion setting says.",
            )
            .with_keywords(&[
                "reduce",
                "reduced",
                "animation",
                "animations",
                "animate",
                "blink",
                "caret",
                "cursor",
                "breathe",
                "pulse",
                "still",
                "accessibility",
            ]),
        true,
        widgets::segmented(
            Motion::ALL
                .into_iter()
                .map(|motion| Segment {
                    label: motion.label(),
                    selected: chosen == motion,
                    command: Some(SettingsAction::SetMotion(motion).into()),
                    state: state.control(keyed("motion", motion)),
                })
                .collect(),
            ui,
        ),
        ui,
    )]
}
/// The "Text" category: how big the terminal's own type is, and which family
/// it is set in.
///
/// The size is a control; the family is a fact. Changing a family means
/// re-selecting four faces, re-measuring the cell and resizing every pty in
/// the window against a list of what is installed — and there is no element to
/// choose from such a list with, because `crookui_core` has no text field and
/// no combo box. So the family is set in the settings file, under
/// `font_family`, and this row says which one answered.
fn text_category(workspace: &Workspace) -> Vec<Entry> {
    let ui = workspace.fonts().ui;
    let state = workspace.settings_page();
    let general = workspace.general();
    let size = general.font_size();

    // `None` at each end of the range, which draws the button de-emphasised
    // and inert — the same "there is nothing to do here" the reset button has.
    let step = |by: f32| {
        let next = general.zoomed(by);
        (next != size).then(|| SettingsAction::SetFontSize(next).into())
    };

    let size_row = widgets::row(
        Words::new("Text size")
            .with_description("How big the terminal's own text is. Every pane resizes with it.")
            .with_keywords(&["font", "zoom", "bigger", "smaller", "scale", "type"]),
        true,
        widgets::stepper(
            format!("{size}"),
            step(-FONT_SIZE_STEP),
            state.control(named("font-smaller")),
            step(FONT_SIZE_STEP),
            state.control(named("font-bigger")),
            ui,
        ),
        ui,
    );

    // What the settings file asked for, which is not quite the same as what
    // answered: a family is resolved once, at startup, and a name nothing on
    // this machine answers to falls back with a line in the log. The note
    // under the row says so rather than this row pretending to know.
    let chosen = workspace
        .settings()
        .font_family()
        .map_or_else(|| "System default".to_owned(), str::to_owned);

    vec![
        size_row,
        widgets::fact(
            Words::new("Font").with_keywords(&["family", "typeface", "monospace", "font_family"]),
            chosen,
            false,
            workspace.fonts(),
        ),
        widgets::note(
            "The font is whichever monospace family this machine calls its default, unless the \
             settings file names another under \"font_family\". It is read once, when Crook \
             starts, and a name nothing answers to is a line in the log and the default.",
            ui,
        ),
    ]
}
/// The "Theme" category: which theme is in force, and the way to another.
///
/// Warp's shape exactly. The settings page does not list themes — it shows
/// *the* theme, as a live preview beside its name, and clicking the row opens
/// the Themes panel. The reason is worth keeping: a list of themes on a
/// settings page is a list you look at instead of your work, and the panel
/// exists so that a theme is judged against a running shell rather than
/// against a card.
fn theme_category(workspace: &Workspace) -> Vec<Entry> {
    let ui = workspace.fonts().ui;
    let fonts = workspace.fonts();
    let state = workspace.settings_page();

    vec![
        widgets::current_theme_row(
            Words::new("Current theme")
                .with_description("Choose another, or make one")
                .with_keywords(&[
                    "colour",
                    "color",
                    "palette",
                    "dark",
                    "light",
                    "scheme",
                    "appearance",
                ]),
            theme_preview::card(
                crate::theme::theme(),
                theme_preview::ROW_CARD,
                false,
                None,
                state.control(named("theme-row")),
                fonts,
            ),
            workspace.theme_name().to_owned(),
            ThemeAction::OpenPanel.into(),
            state.control(named("theme-row-button")),
            ui,
        ),
        widgets::row(
            Words::new("Follow the desktop")
                .with_description(
                    "Use one theme while the desktop is light and another while it is dark.",
                )
                .with_keywords(&["system", "light", "dark", "auto", "appearance", "os"]),
            true,
            widgets::switch(
                workspace.general().use_system_theme,
                Some(SettingsAction::ToggleFollowSystemTheme.into()),
                state.control(named("follow-system-theme")),
            ),
            ui,
        ),
        widgets::fact(
            Words::new("Light / dark").with_keywords(&["pair", "system", "theme"]),
            format!(
                "{} / {}",
                workspace.settings().light_theme(),
                workspace.settings().dark_theme()
            ),
            false,
            fonts,
        ),
        widgets::note(
            "While the desktop is being followed, choosing a theme sets the half it is currently \
             in, so the other one is left as it was. The pair is remembered whether or not the \
             switch is on.",
            ui,
        ),
        widgets::note(
            "Themes are read from your themes folder in Warp's own file format, so a theme \
             written for Warp works here unchanged. Drop a .yaml in and open the panel again.",
            ui,
        ),
        {
            // A path, or the word "nowhere" with the reason under the label:
            // a sentence drawn as a path is cut from its start in a narrow
            // window, and the first word is the one that answers.
            let mut themes_folder = Words::new("Themes folder").with_keywords(&[
                "yaml",
                "warp",
                "import",
                "custom",
                "directory",
                "path",
                "file",
            ]);
            //
            // A folder that is there gets the button that opens it, which is
            // where a theme is dropped; one that is not yet made gets the
            // button that copies its path, since there is nothing to open.
            match crate::theme::user_themes_directory() {
                Some(path) if path.is_dir() => widgets::path_with_control(
                    themes_folder,
                    path.display().to_string(),
                    widgets::text_button(
                        "Open",
                        workspace
                            .host()
                            .action(&open_themes())
                            .map(WorkspaceAction::Run),
                        state.control(named("open-themes")),
                        ui,
                    ),
                    fonts,
                ),
                Some(path) => widgets::path(themes_folder, path.display().to_string(), fonts),
                None => {
                    themes_folder = themes_folder
                        .with_description("This machine has no configuration directory.");
                    widgets::fact(themes_folder, "nowhere".to_owned(), false, fonts)
                }
            }
        },
    ]
}
/// The "Rows" category: which fact goes on which line, and which chips a row
/// carries.
fn rows_category(workspace: &Workspace) -> Vec<Entry> {
    let options = workspace.options();
    let ui = workspace.fonts().ui;
    let state = workspace.settings_page();

    // The two conditions the gear menu resolves by hiding controls. The page
    // greys them instead, and this is the whole of the difference: one bool
    // read twice, rather than two branches that build different pages.
    let expanded = options.density == Density::Expanded;

    let mut rows = vec![widgets::choice_group(
        Words::new("Pane title as")
            .with_description("Which fact a row leads with. The others fill the lines below it.")
            .with_keywords(&["title", "name", "command", "directory", "branch", "leading"]),
        true,
        [
            PrimaryInfo::Command,
            PrimaryInfo::WorkingDirectory,
            PrimaryInfo::Branch,
        ]
        .into_iter()
        .map(|primary| {
            widgets::choice(
                primary.label(),
                options.primary_info == primary,
                Some(OptionsAction::SetPrimaryInfo(primary).into()),
                state.control(keyed("primary-info", primary)),
                ui,
            )
        })
        .collect(),
        ui,
    )];

    // Against the *resolved* subtitle, so the check is never beside an option
    // the strip is silently overriding — the same read the gear menu does, and
    // for the same reason.
    let chosen = resolve_subtitle(options.primary_info, options.subtitle);
    rows.push(widgets::choice_group(
        Words::new("Additional metadata")
            .with_description(
                "What a compact row's second line says. An expanded row chooses for itself.",
            )
            .with_keywords(&["subtitle", "second", "line", "under", "branch", "directory"]),
        !expanded,
        subtitle_options_for(options.primary_info)
            .into_iter()
            .map(|subtitle| {
                widgets::choice(
                    subtitle.label(),
                    chosen == subtitle,
                    (!expanded).then(|| OptionsAction::SetSubtitle(subtitle).into()),
                    state.control(keyed("subtitle", subtitle)),
                    ui,
                )
            })
            .collect(),
        ui,
    ));

    // Crook's own rows, after Warp's two and in the order the things they
    // describe come in on a row: the mark is at its head, the number is on
    // the title line, the chips are under it, and the card is beside it.
    rows.push(widgets::row(
        Words::new("Status marks")
            .with_description(
                "What the mark at the head of a row says the agent's status with: a disc in \
                 the status colour with a small glyph in it when the agent wants a look, or a \
                 larger glyph per state in place of the disc.",
            )
            .with_keywords(&[
                "dot", "glyph", "icon", "shape", "colour", "color", "blind", "status", "running",
                "waiting", "failed", "idle",
            ]),
        true,
        widgets::segmented(
            [StatusMarks::Dots, StatusMarks::Glyphs]
                .into_iter()
                .map(|marks| Segment {
                    label: marks.label(),
                    selected: options.status_marks == marks,
                    command: Some(OptionsAction::SetStatusMarks(marks).into()),
                    state: state.control(keyed("status-marks", marks)),
                })
                .collect(),
            ui,
        ),
        ui,
    ));

    rows.push(widgets::row(
        Words::new("Show tab numbers")
            .with_description(
                "Each row leads with its tab's place in the list, which is the number the \
                 tab-by-position chord selects it by.",
            )
            .with_keywords(&["number", "index", "position", "ordinal", "digit", "chord"]),
        true,
        widgets::switch(
            options.show_tab_numbers,
            Some(OptionsAction::ToggleShowTabNumbers.into()),
            state.control(named("show-tab-numbers")),
        ),
        ui,
    ));

    rows.push(widgets::row(
        Words::new("Sort tabs by recent activity")
            .with_description(
                "The tab something last happened in goes to the top: a command or a turn you \
                 started, or an agent stopping, asking or failing. Pinned tabs stay first, a \
                 group moves as one, and each row says when. Off gives back the order you \
                 arranged.",
            )
            .with_keywords(&[
                "sort", "order", "recent", "activity", "latest", "chat", "inbox", "time", "arrange",
            ]),
        true,
        widgets::switch(
            options.sort_by_activity,
            Some(OptionsAction::ToggleSortByActivity.into()),
            state.control(named("sort-by-activity")),
        ),
        ui,
    ));

    rows.push(widgets::row(
        Words::new("Show the PR link chip")
            .with_description(
                "The pull request the agent in a pane said it opened, as a chip that opens \
                 it. Crook asks no forge for it.",
            )
            .with_keywords(&["pull", "request", "github", "forge", "link", "chip"]),
        expanded,
        widgets::switch(
            options.show_pr_link,
            expanded.then_some(OptionsAction::ToggleShowPrLink.into()),
            state.control(named("show-pr-link")),
        ),
        ui,
    ));

    rows.push(widgets::row(
        Words::new("Show the diff stats chip")
            .with_description(
                "Added and removed lines in the row's repository, and the commits since the \
                 base once a branch has some. Expanded rows only.",
            )
            .with_keywords(&[
                "diff", "stats", "added", "removed", "lines", "git", "chip", "commits",
            ]),
        expanded,
        widgets::switch(
            options.show_diff_stats,
            expanded.then_some(OptionsAction::ToggleShowDiffStats.into()),
            state.control(named("show-diff-stats")),
        ),
        ui,
    ));

    rows.push(widgets::row(
        Words::new("Show details on hover")
            .with_description("Opens a card beside a row with everything the row had no space for.")
            .with_keywords(&["hover", "card", "detail", "tooltip", "popup", "preview"]),
        true,
        widgets::switch(
            options.show_details_on_hover,
            Some(OptionsAction::ToggleShowDetailsOnHover.into()),
            state.control(named("show-details-on-hover")),
        ),
        ui,
    ));

    // Warp's reset button, and Warp's trick with it: it is drawn dead and does
    // nothing while there is nothing to reset, which makes it the page's only
    // indication that anything on it has been changed from the default.
    let changed = options != TabOptions::default();
    rows.push(widgets::row(
        Words::new("Tab options")
            .with_description("Every option on this page, back to what a fresh install opens with.")
            .with_keywords(&["reset", "default", "restore", "undo", "revert"]),
        changed,
        widgets::text_button(
            "Reset to defaults",
            changed.then_some(SettingsAction::ResetTabOptions.into()),
            state.control(named("reset-tab-options")),
            ui,
        ),
        ui,
    ));

    rows
}
