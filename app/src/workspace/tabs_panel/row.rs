//! One row of the panel, in either density.
//!
//! Warp switches densities with two lines at `vertical_tabs.rs:2304-2308`:
//! a `match` over the setting picking between `render_compact_pane_row` and
//! `render_pane_row`, two whole functions with the same signature that both
//! end in the same `render_pane_row_element`. That split is copied here rather
//! than collapsed into one renderer taking a flag, because the divergence is
//! real — a different number of lines, at different sizes, with different gaps,
//! and chips in one and not the other — and a single function threading a
//! `Density` through six decisions is how a row ends up looking like a taller
//! version of the other one.
//!
//! # What is the same in both, and is easy to get wrong
//!
//! The padding is `8` on all four sides in **both**. The leading icon is `24`
//! in **both**. `COMPACT_ICON_SIZE = 16.` exists in Warp and is a trap: it is
//! used only for the density segment's glyph inside the options popup
//! (`vertical_tabs.rs:6400`), never in a row. Corner radius, border, hover and
//! selection are identical too. What changes is the text column, and only the
//! text column.
//!
//! # Two places this row is not Warp's, on purpose
//!
//! **`Expanded`'s description line is always drawn**, with an empty string
//! when the session has nothing to put there. Warp's terminal rows always have
//! both a command and a working directory; a Crook session whose directory was
//! deleted out from under it does not, and letting the line disappear would
//! make that row 14px shorter than its neighbours.
//!
//! **The mark at the head of the row is not this file's any more.** It is two
//! slots — `tab.row.mark` and the badge on its corner — declared by
//! `crook/tabs`, which draws the status disc — or a status glyph, when the
//! Appearance page's "Status marks" asks for one — when nothing has taken
//! them. See [`crate::plugins::tabs`] for why the disc is what the host draws
//! rather than a contribution competing with a plugin's.
//!
//! **The title line can lead with the tab's number.** Off by default and
//! Warp has no such thing; it is the number `cmd-1`…`cmd-8` (`alt-` off
//! macOS) selects the tab by, and once tabs are named there is no other way
//! to see which one `cmd-4` means. It is the tab's place in the strip — the
//! count [`Binding::SelectTab`](crate::input_keys::Binding::SelectTab)
//! uses — so every row of a split tab carries the same number, and a group's
//! members count on from the tab before the group rather than from one. It
//! sits between the mark and the title rather than in the mark's slot, which
//! a plugin may have taken, and on the title's own line at the title's own
//! size, so a row is exactly as tall with it as without.
//!
//! **There is a close button in the trailing edge**, in a slot reserved on
//! every row in every state. Warp closes a tab from a floating action belt
//! that overhangs the tab's top-right corner — an overlay — and a row already
//! spends its one overlay on the hover detail card. A reserved slot costs 16px
//! of a 248px column and keeps the panel usable with a mouse; the alternative
//! was a layout in which the only way to close a tab is a keystroke.

use crookui_core::elements::{MouseStateHandle, WINDOW_INSET};
use crookui_core::fonts::{FamilyId, Weight};
use crookui_core::prelude::*;

use crate::plugins::tabs::TabRow;
use crate::settings::{Density, Granularity, TabOptions};
use crate::tab::{PaneId, TabAction, TabColor, TabId};
use crate::theme::theme;

use super::super::action::{TabMenuAction, WorkspaceAction};
use super::super::row_content::{
    Chips, DetailSection, RowFacts, activity_label, detail_card, detail_panes, metadata_line,
};
use super::super::tooltip::{Named, TipKey};
use super::super::view::Workspace;
use super::super::window_room::WindowRoom;
use super::super::{CLOSE_BUTTON_SIZE, CLOSE_ICON_SIZE};

/// Warp's `ICON_WITH_STATUS_GAP`, between the icon and the text column.
const ICON_GAP: f32 = 8.;

/// Warp's `ROW_CORNER_RADIUS`.
const ROW_RADIUS: f32 = crate::style::radius::SMALL;

/// How strong the wash on a waiting row is, out of 255.
///
/// Enough to be seen against the panel from across a room and not enough to
/// fight the text on it: the amber is the terminal's own bright yellow, which
/// at full strength is a warning and at this strength is a note.
const WAITING_WASH_ALPHA: u8 = 28;

/// The wash a waiting row wears, for the one other box that wears it: a
/// folded group's heading, which is standing in for the rows it hides.
pub(in crate::workspace) fn waiting_wash() -> Color {
    theme().usage_high.with_alpha(WAITING_WASH_ALPHA)
}

/// Warp's row padding: `Padding::uniform(8.)`, in both densities.
///
/// Read outside this file by [`rail`](super::rail), which puts the elbow of a
/// group's tree at the middle of the mark this padding is above.
pub(super) const ROW_PADDING: f32 = 8.;

/// The title line, in both densities.
const TITLE_SIZE: f32 = crate::style::text::BODY;

/// A `Compact` row's second line.
const SUBTITLE_SIZE: f32 = crate::style::text::CAPTION;

/// An `Expanded` row's second line.
///
/// The body size, not the caption. Warp's `render_text_line` hardcodes `12.`
/// and only line 3's left text, the `Compact` subtitle and the group header
/// are its 10pt, which Crook sets at the 11pt caption. Rendering this at the
/// caption makes `Expanded` look like a taller `Compact` instead of a
/// different row.
const DESCRIPTION_SIZE: f32 = crate::style::text::BODY;

/// The time a row in a list sorted by activity says something last happened.
const ACTIVITY_SIZE: f32 = crate::style::text::CAPTION;

/// The gap between a `Compact` row's two lines.
const COMPACT_LINE_GAP: f32 = 1.;

/// The gap above each line of an `Expanded` row after the first.
const EXPANDED_LINE_GAP: f32 = 2.;

/// The gap between the tab's number and the title it leads.
///
/// Four: the number is the title's size in the title's face, and at less
/// than this `1 kettle` reads as one word.
const NUMBER_GAP: f32 = 4.;

/// The gap between a panel row and the detail card it opens.
///
/// Warp's `DETAIL_SIDECAR_HORIZONTAL_GAP`. The card opens on the side away
/// from the panel, which for a panel on the left is the right.
const CARD_GAP: f32 = 12.;

/// One row: the pane it stands for, drawn at the density the options ask for.
pub(super) fn render(
    workspace: &Workspace,
    tab: TabId,
    pane: PaneId,
    app: &AppContext,
) -> Box<dyn Element> {
    let strip = workspace.tabs();
    let options = workspace.options();
    let ui = workspace.fonts().ui;

    let (Some(tab_data), Some(interaction)) = (strip.get(tab), workspace.interaction(pane)) else {
        // Unreachable: the ids came from `rows`, and `Workspace::apply` is the
        // only thing that can open a pane and always adds its mouse state.
        log::error!("pane {pane:?} has no tab or no interaction state and was skipped");
        return Empty::new().finish();
    };
    let Some(pane_data) = tab_data.panes().get(pane) else {
        log::error!("pane {pane:?} is not in the tab `rows` paired it with");
        return Empty::new().finish();
    };

    let session = pane_data.session();
    let git = workspace.git_facts(session, app);
    let status = pane_data.status();
    let home = workspace.home();

    // Whether the menu this row's right press opens is up, and up on *this*
    // row. Every row opens one — it used to be the focused pane's row alone,
    // because the menu was about the tab and only that row stood for it, and
    // the menu is now about the row: half its entries name the pane the row
    // draws. A row with nothing to say is no longer possible either, so
    // nothing here decides whether the gesture works.
    let menu_is_open = workspace.tab_context_menu().pane == Some(pane);

    // A conjunction, and that is the whole of what `Panes` granularity is for:
    // the active tab's container is lifted while only its focused pane's row
    // is selected, so "which tab" and "which pane" stay two separate signals.
    // Painting every row of the active tab as selected loses the distinction.
    let is_selected = strip.is_active(tab) && tab_data.panes().is_focused(pane);
    // Waiting is a fact about a pane nobody is looking at, so the selected
    // row never is — which is what keeps the two washes from ever meeting.
    //
    // Under `Tabs` a row stands for its whole tab and names only its focused
    // pane, so it is washed for any of the tab's panes that is asking: a
    // split's other pane rang, the header said "1 waiting", and no row in the
    // panel was amber — the request was nowhere a person could find it, the
    // case `group_rollup` exists for when a fold hides the row. The active
    // tab's panes are all on screen, so its row still never is.
    let is_waiting = match options.granularity {
        Granularity::Panes => session.is_asking(is_selected),
        Granularity::Tabs => {
            !strip.is_active(tab)
                && tab_data
                    .panes()
                    .iter()
                    .any(|pane| pane.session().is_asking(false))
        }
    };
    // News nobody has read, which asks for nothing: the agent finished or
    // failed, the bell rang, a notification came. A badge and no wash — a
    // chat list's unread dot — because a row that turns amber for an agent
    // that is merely done teaches a person to stop reading amber as "it is
    // waiting for me". Never both: a row that asks says only that.
    let is_unread = !is_waiting
        && match options.granularity {
            Granularity::Panes => session.is_unread(is_selected),
            Granularity::Tabs => {
                !strip.is_active(tab)
                    && tab_data
                        .panes()
                        .iter()
                        .any(|pane| pane.session().is_unread(false))
            }
        };

    // A muted row's badge is grey: there is something to read, and nobody
    // is being called to read it. Under `Tabs` only while every pane with
    // news in it is muted — one that still calls is what the badge is for.
    let is_hushed = is_unread
        && match options.granularity {
            Granularity::Panes => session.muted,
            Granularity::Tabs => !tab_data
                .panes()
                .iter()
                .any(|pane| pane.session().is_unread_aloud(false)),
        };

    // What says a row is muted while there is nothing on it to read: the
    // bell struck through, at the far end with the time. Under `Tabs` only
    // while every pane is, as the badge has it.
    let is_muted = match options.granularity {
        Granularity::Panes => session.muted,
        Granularity::Tabs => tab_data.panes().iter().all(|pane| pane.session().muted),
    };

    // Under `Tabs` the row stands for its whole tab, so its close button
    // closes the tab. Under `Panes` it closes the pane it names, and the tab
    // only goes with it if that was the last one.
    let close_action = match options.granularity {
        Granularity::Panes => TabAction::ClosePane(pane),
        Granularity::Tabs => TabAction::Close(tab),
    };

    // Only a question this window could answer: one it cannot is from some
    // process that named the pane's terminal, and the row would be saying
    // in the agent's place what that process asked. "Why this status" shows
    // it, with why it cannot be answered.
    // Only for a row nobody is at: the copy is of a prompt's worth of text,
    // and the row in front never prints it.
    let draft = (!is_selected)
        .then(|| workspace.input(pane))
        .flatten()
        .map(|input| input.editor().text().to_owned());
    let facts = RowFacts::resolve(session, git, home)
        .asking(
            session,
            workspace
                .asks()
                .answerable_in(pane)
                .map(|ask| ask.summary.as_str()),
        )
        // The row in front of the person says neither: its prompt is on
        // screen, and nothing in it is unseen.
        .preview(session, is_selected, draft.as_deref());
    // One-based, because it is what the chord's key says: `cmd-1` is the
    // first tab. Counted off the strip and not off the rows, so a split tab's
    // rows share it and a filtered-out tab still takes its number with it.
    let number = options
        .show_tab_numbers
        .then(|| strip.index_of(tab).map(|index| index + 1))
        .flatten();
    let chips = match options.density {
        // Warp's `render_compact_pane_row` never calls
        // `render_terminal_right_badges`, which is exactly why the menu hides
        // the two "Show" toggles in this density.
        Density::Expanded => {
            Chips::resolve(session, git, options).linked(pane, interaction.pull_request.clone())
        }
        Density::Compact => Chips::default(),
    };
    if !chips.has_link() {
        // The close button's trap, for the link: a chip that is not drawn
        // this frame never hears the pointer leave, and the guard in the
        // row's click handler would take its last hover for a press on it.
        interaction.pull_request.lock().reset_interaction_state();
    }
    let body = match options.density {
        Density::Compact => compact_column(&facts, number, options, ui),
        Density::Expanded => expanded_column(&facts, &chips, number, options, ui),
    };

    // Made once and lent to whatever is drawing the row's mark, which is
    // this build's `crook/tabs` unless a plugin has taken the slot. Every
    // field of it is something this function already had.
    let row = TabRow {
        tab,
        pane,
        title: session.display_title(),
        active: strip.is_active(tab),
        status,
        directory: session.working_directory.as_deref(),
        git,
        // Which of the rows in this directory it is, which is all that tells
        // two of them apart: every session starts where Crook was started, so
        // a plugin naming a row by where it works sees one row until this
        // counts past them. See `plugins::tabs::place_ordinal`.
        nth: crate::plugins::tabs::place_ordinal(strip, pane),
    };

    // The chord only on the row it would act on: `close-pane` closes the
    // focused pane, and printed beside the × of a row it does not reach it
    // would be saying something untrue about the key. `close-tab` is the
    // palette's, which closes the active tab.
    let close_named = match options.granularity {
        Granularity::Panes => workspace.named(
            CLOSE_PANE_TIP.of(pane),
            "Close pane",
            is_selected.then_some("crook/window/close-pane"),
        ),
        Granularity::Tabs => workspace.named(
            CLOSE_TAB_TIP.of(tab),
            "Close tab",
            is_selected.then_some("crook/tabs/close-tab"),
        ),
    };
    // Only in a list sorted by it, where it is what the order means; in a
    // list a person arranged it would be one more fact on every row that
    // explains nothing about where the row is. The tab's under `Tabs`, where
    // the row stands for all of its panes and is placed by the latest.
    let activity = options
        .sort_by_activity
        .then(|| match options.granularity {
            Granularity::Panes => session.last_activity,
            Granularity::Tabs => tab_data.last_activity(),
        })
        .flatten()
        .map(|at| activity_label(at, std::time::SystemTime::now()));
    let close_state = interaction.close.clone();
    let guard = interaction.close.clone();
    let link = interaction.pull_request.clone();
    let color = tab_data.color();

    let element = Hoverable::new(interaction.chip.clone(), move |state| {
        let hovered = state.is_hovered();
        let show_close = hovered || is_selected;
        if !show_close {
            // A row that stopped drawing its close button must also stop
            // believing the pointer is on it, or the guard in the click
            // handler below would swallow this row's next click forever.
            close_state.lock().reset_interaction_state();
        }

        let mut content = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_spacing(ICON_GAP)
            // Warp's rule: the icon reads as a heading beside a multi-line
            // column and as a bullet beside a single line.
            .with_cross_axis_alignment(if body.is_multiline {
                CrossAxisAlignment::Start
            } else {
                CrossAxisAlignment::Center
            })
            .with_child(crate::plugins::tabs::mark(workspace, &row, app))
            .with_child(Expanded::new(1., body.column).finish());
        // At the far end of the title's line, where a chat list has it, and
        // in the caption's size and the muted colour: it is read after the
        // name, by somebody asking why the row is where it is.
        if is_muted {
            content.add_child(
                Icon::new(Lucide::BellOff, MUTED_ICON)
                    .with_color(theme().text_muted)
                    .finish(),
            );
        }
        if let Some(activity) = activity {
            content.add_child(
                Text::new(activity, ui, ACTIVITY_SIZE)
                    .with_color(theme().text_muted)
                    .finish(),
            );
        }
        row_shell(
            content
                .with_child(close_slot(
                    close_action,
                    close_state.clone(),
                    show_close,
                    close_named,
                    is_unread.then(|| unread_badge(None, is_hushed, ui)),
                ))
                .finish(),
            is_selected,
            hovered,
            is_waiting,
            color,
        )
    })
    .on_click(move |_, ctx, _| {
        // The close button is a descendant, so a release over it hit-tests
        // true for both. Focusing a pane that has just been closed is a no-op,
        // but activating a row as it disappears still flickers. The pull
        // request chip is one too, and a press on a link is a press on the
        // link: the browser comes up, and the tab under it stays where it was.
        if guard.lock().is_hovered() || link.lock().is_hovered() {
            return;
        }
        ctx.dispatch_typed_action(WorkspaceAction::Tab(TabAction::FocusPane(pane)));
    })
    .on_middle_click(move |_, ctx, _| {
        ctx.dispatch_typed_action(WorkspaceAction::Tab(close_action));
    })
    // The secondary button opens the menu, which is what the secondary button
    // does on a row in every desktop there is.
    .on_right_click(move |_, ctx, _| {
        ctx.dispatch_typed_action(super::super::tab_context_menu::open(tab, pane));
    })
    .on_hover(move |entered, _, ctx, _| {
        ctx.dispatch_typed_action(WorkspaceAction::HoverRow { pane, entered });
    })
    .finish();

    if menu_is_open {
        // Below the row and inside the panel. Beside it — where the card goes
        // — would put a 260px menu over the body, which is the same argument
        // that right-aligns the list's own options menu in this column. Above
        // it for a row too near the foot of the window for the menu to fit
        // under, rather than slid up over the row it was opened on.
        let mut stack = Stack::new().with_child(element);
        stack.add_anchored_overlay_child(
            Dismiss::new(super::super::tab_context_menu::render(workspace, app))
                .modal()
                .on_dismiss(|ctx, _| {
                    ctx.dispatch_typed_action(WorkspaceAction::TabMenu(TabMenuAction::Close));
                })
                .finish(),
            AnchorTo {
                flip_to_fit: true,
                ..AnchorTo::below(vec2f(0., 4.))
            },
        );
        return stack.finish();
    }

    if !workspace.shows_details_for(pane) {
        return element;
    }

    let sections: Vec<DetailSection<'_>> = detail_panes(tab_data, pane, options.granularity)
        .into_iter()
        .map(|pane| DetailSection {
            session: pane.session(),
            facts: workspace.git_facts(pane.session(), app),
            status: pane.status(),
        })
        .collect();

    let mut stack = Stack::new().with_child(element);
    // Beside the row rather than below it, and on the side away from the
    // panel: a card hung under a panel row would cover the rows the pointer is
    // about to travel to. Warp opens its sidecar on the far side for the same
    // reason. The only overlay on this stack — a row hit-tests against the
    // topmost overlay that existed when it painted, so a second would make the
    // row unclickable.
    // Narrowed to the room the window leaves right of the panel, the gap and
    // the window's inset: a card built for 320 in a window 480 wide stood
    // 245 from the left and ran 85 past the right edge, its last words and
    // its corner cut off. The card's own texts give way, each cut with a
    // mark where it runs out.
    stack.add_anchored_overlay_child(
        WindowRoom::new(detail_card(&sections, home, ui))
            .with_width_right_of(
                workspace.tabs_panel_width() + CARD_GAP + WINDOW_INSET,
                CARD_LEAST_WIDTH,
            )
            .finish(),
        AnchorTo {
            parent: Corner::TopRight,
            child: Corner::TopLeft,
            offset: vec2f(CARD_GAP, 0.),
            keep_on_screen: true,
            // A 320px card beside a 248px panel needs a window 559 wide to
            // fit, and one can be dragged down to 480. Without this the
            // on-screen slide lands it on top of the rows it is anchored to:
            // the row under it stops hit-testing as hovered, so the card is
            // torn down and re-armed frame after frame, and the close button
            // beneath it cannot be reached at all. Warp narrows its sidecar to
            // 240 and then lets it clip off the window edge rather than move
            // back over the panel; Crook narrows it to the room the window
            // leaves — see `WindowRoom` — and keeps this for a window with
            // less room than the card's least width.
            keep_clear_of_parent: true,
            flip_to_fit: false,
        },
    );
    stack.finish()
}

/// The least the card is narrowed to. Under this the lines on it say nothing
/// a row does not, and the clip off the window's edge is the lesser evil.
const CARD_LEAST_WIDTH: f32 = 160.;

/// A row's text column, and whether the icon beside it has more than one line
/// to align against.
struct RowBody {
    column: Box<dyn Element>,
    is_multiline: bool,
}

/// `Compact`: a title, and a subtitle when the chosen fact has a value.
///
/// Warp's `render_compact_pane_row`. The column's spacing is 1, and the row
/// really does lose 12px of height when the subtitle is absent — the icon is
/// the floor, so a subtitle-less row is exactly as tall as the icon plus the
/// padding.
fn compact_column(
    facts: &RowFacts,
    number: Option<usize>,
    options: TabOptions,
    ui: FamilyId,
) -> RowBody {
    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Start)
        .with_spacing(COMPACT_LINE_GAP)
        .with_child(title_line(facts, number, options, ui));

    // Resolved here as well as in the menu: a menu that ticked the stored
    // value would put a check beside an option this line is overriding.
    let subtitle = facts.subtitle(options);
    let is_multiline = subtitle.is_some();
    if let Some(subtitle) = subtitle {
        column.add_child(subtitle.render(SUBTITLE_SIZE, theme().text_muted, Weight::Normal, ui));
    }

    RowBody {
        column: column.finish(),
        is_multiline,
    }
}

/// `Expanded`: a title, a description, and a height-locked metadata line.
///
/// Warp's `render_pane_row` through `render_terminal_row_content`. The column
/// has no spacing of its own; the second and third children each carry a 2px
/// top margin, which is the same arithmetic said in the place Warp says it.
fn expanded_column(
    facts: &RowFacts,
    chips: &Chips,
    number: Option<usize>,
    options: TabOptions,
    ui: FamilyId,
) -> RowBody {
    let description = facts
        .description(options.primary_info)
        // An empty line rather than no line: see the module docs. The row's
        // height must not depend on whether a session has a working directory.
        .map_or_else(
            || {
                Text::new("", ui, DESCRIPTION_SIZE)
                    .with_color(theme().text_muted)
                    .finish()
            },
            |line| line.render(DESCRIPTION_SIZE, theme().text_muted, Weight::Normal, ui),
        );

    let column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        // Stretch, so the metadata line below gets the column's full width to
        // push its chips to the far end of.
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
        .with_child(title_line(facts, number, options, ui))
        .with_child(
            Container::new(description)
                .with_margin_top(EXPANDED_LINE_GAP)
                .finish(),
        )
        .with_child(
            Container::new(metadata_line(
                facts.metadata(options.primary_info),
                chips,
                ui,
            ))
            .with_margin_top(EXPANDED_LINE_GAP)
            .finish(),
        )
        .finish();

    RowBody {
        column,
        is_multiline: true,
    }
}

/// The title line of either density: the title, led by the tab's number when
/// there is one to show, and by the machine the pane is on when that is not
/// this one.
///
/// The number is muted where the title is not, so the eye lands on the name
/// and reads the digit only when it goes looking for one; it is the title's
/// size so the two share a baseline and the line is no taller for it. The
/// title yields to the number and not the other way round — a `10` must
/// never be cut to a `1` by a long name, since a wrong number is worse than a
/// shorter title.
///
/// The host is the number's kind of fact and drawn the number's way, muted
/// and at the title's size, so `buildbox app` reads as a place and a name.
/// On the title line, because it is the one line every density and every
/// "Pane title as" draws: a pane on another machine shows no branch and no
/// diff, and a row that did not say why would look like one outside any
/// repository. It gives way before the title does, past a third of the line,
/// with a mark where it is cut: the name is the row's, and the host is the
/// card's to spell out.
fn title_line(
    facts: &RowFacts,
    number: Option<usize>,
    options: TabOptions,
    ui: FamilyId,
) -> Box<dyn Element> {
    let title = facts.title(options.primary_info).render(
        TITLE_SIZE,
        theme().text_primary,
        Weight::Normal,
        ui,
    );
    if number.is_none() && facts.host().is_none() {
        return title;
    }

    let mut line = Flex::row()
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_spacing(NUMBER_GAP);
    if let Some(number) = number {
        line.add_child(
            Text::new(number.to_string(), ui, TITLE_SIZE)
                .with_color(theme().text_muted)
                .finish(),
        );
    }
    if let Some(host) = facts.host() {
        line.add_child(
            Shrinkable::new(
                1.,
                Text::new(host.to_owned(), ui, TITLE_SIZE)
                    .with_color(theme().text_muted)
                    .with_ellipsis(Cut::End)
                    .finish(),
            )
            .finish(),
        );
    }
    line.with_child(Shrinkable::new(2., title).finish())
        .finish()
}

/// The box every row is drawn in, at either density.
///
/// Warp's `render_pane_row_element(props, Padding::uniform(8.), true, ..)`,
/// which both of its density functions call with exactly those arguments.
///
/// The border is present in every state and merely changes colour, because
/// Crook's border participates in layout: drawing it only when selected would
/// make the selected row two pixels taller than its neighbours and move the
/// whole list every time the selection changed. That costs the row 2px against
/// Warp's arithmetic and costs it nothing against itself.
fn row_shell(
    content: Box<dyn Element>,
    is_selected: bool,
    is_hovered: bool,
    is_waiting: bool,
    color: Option<TabColor>,
) -> Box<dyn Element> {
    // A waiting row is washed in the colour its dot already shows, faintly:
    // the dot is nine pixels and a person scanning a long list wants the
    // whole row to say it. Hovering lifts it the way it lifts any row, since
    // a pointer over a row is a person already looking.
    let background = if is_selected {
        theme().overlay_2
    } else if is_hovered {
        theme().overlay_1
    } else if is_waiting {
        waiting_wash()
    } else {
        Color::TRANSPARENT
    };

    // The colour is a stripe down the leading edge and not the disc, because
    // the disc is already saying what the agent is doing. It is *inside* the
    // clip and before the padding, so it runs the row's full height and stops
    // at its rounded corners like everything else the row draws.
    let content: Box<dyn Element> = match color {
        Some(color) => Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_child(
                ConstrainedBox::new(
                    Container::new(Empty::new().finish())
                        .with_background_color(theme().terminal.bright[color.index()])
                        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(STRIPE_RADIUS)))
                        .finish(),
                )
                .with_width(STRIPE_WIDTH)
                .finish(),
            )
            .with_child(
                Expanded::new(
                    1.,
                    Container::new(content)
                        .with_margin_left(STRIPE_GAP)
                        .finish(),
                )
                .finish(),
            )
            .finish(),
        None => content,
    };

    Container::new(
        // A 63px row's chips can otherwise overhang into the next row's hit
        // area, where they would be drawn *and* clickable.
        Clipped::new(content).finish(),
    )
    .with_uniform_padding(ROW_PADDING)
    .with_background_color(background)
    .with_border(Border::all(1.).with_border_color(if is_selected {
        theme().overlay_3
    } else {
        Color::TRANSPARENT
    }))
    .with_corner_radius(CornerRadius::with_all(Radius::Pixels(ROW_RADIUS)))
    .finish()
}

/// How wide the colour stripe on a coloured row is.
///
/// Three, which is a mark rather than a band: it has to be findable running a
/// finger down a column of rows and must not read as a second column.
const STRIPE_WIDTH: f32 = 3.;

/// Its corner radius, so it reads as a lozenge rather than a cut edge.
const STRIPE_RADIUS: f32 = 1.5;

/// The gap between the stripe and what the row was already drawing.
const STRIPE_GAP: f32 = 6.;

/// What names a pane row's ×, and what `--tooltip` calls it.
pub(super) const CLOSE_PANE_TIP: TipKey = TipKey::new("close-pane");

/// A tab row's.
pub(super) const CLOSE_TAB_TIP: TipKey = TipKey::new("close-tab");

/// A group heading's.
pub(super) const CLOSE_GROUP_TIP: TipKey = TipKey::new("close-group");

/// How big the struck-through bell on a muted row is: the caption's size,
/// which is the size of the time it sits beside.
const MUTED_ICON: f32 = 12.;

/// How wide the badge on a row with something unread is: half the slot it
/// sits in, so it reads as a dot beside the row's time and not as a second
/// status disc.
const UNREAD_DOT: f32 = 8.;

/// The badge a row wears while something in it is unread — a dot — and a
/// folded group's heading wears for the rows it hides, with `count` of them
/// written on it.
///
/// The accent and not the amber: it is the colour of something to read, and
/// the amber is kept for a row that is waiting for an answer. Told from the
/// status disc by where it is — the far end of the row, where the close
/// button comes up under the pointer — and not by its colour alone.
///
/// Grey while `hushed` — the row is muted — which is a chat list's way of
/// saying there is something here and no hurry about it.
pub(super) fn unread_badge(count: Option<usize>, hushed: bool, ui: FamilyId) -> Box<dyn Element> {
    let fill = if hushed {
        theme().text_muted
    } else {
        theme().accent_fill()
    };
    let Some(count) = count else {
        return Align::new(
            ConstrainedBox::new(
                Container::new(Empty::new().finish())
                    .with_background_color(fill)
                    .with_corner_radius(CornerRadius::with_all(Radius::Percentage(50.)))
                    .finish(),
            )
            .with_width(UNREAD_DOT)
            .with_height(UNREAD_DOT)
            .finish(),
        )
        .finish();
    };
    Container::new(
        Align::new(
            Text::new(unread_count_label(count), ui, crate::style::text::CAPTION)
                .with_color(theme().ink_on(fill))
                .finish(),
        )
        .finish(),
    )
    .with_background_color(fill)
    .with_corner_radius(CornerRadius::with_all(Radius::Percentage(50.)))
    .finish()
}

/// What the count on a heading's badge says: the number, while it is one
/// digit, and `9+` past that — the badge is the size of the close button it
/// trades places with, and holds two characters.
pub(in crate::workspace) fn unread_count_label(count: usize) -> String {
    match count {
        0..=9 => count.to_string(),
        _ => "9+".to_owned(),
    }
}

/// A fixed square, holding the close button, or `badge` while the button is
/// not drawn, or nothing, and the card that names the button.
///
/// The badge and the button share the square because they are never wanted
/// together: the button comes up under the pointer or on the row in front,
/// and a row somebody is pointing at or looking at is one they are reading.
///
/// A group's heading takes the same one: it is the same gesture on the same
/// kind of thing, and a second close button drawn a second way is how the two
/// end up different sizes.
pub(super) fn close_slot(
    action: TabAction,
    state: MouseStateHandle,
    visible: bool,
    named: Named,
    badge: Option<Box<dyn Element>>,
) -> Box<dyn Element> {
    let inner: Box<dyn Element> = if visible {
        let button = Hoverable::new(state, move |state| {
            let hovered = state.is_hovered();
            Container::new(
                Align::new(
                    Icon::new(Lucide::X, CLOSE_ICON_SIZE)
                        .with_color(if hovered {
                            theme().text_primary
                        } else {
                            theme().text_muted
                        })
                        .finish(),
                )
                .finish(),
            )
            .with_background_color(if hovered {
                theme().overlay_3
            } else {
                Color::TRANSPARENT
            })
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                crate::style::radius::SMALL,
            )))
            .finish()
        })
        .on_click(move |_, ctx, _| ctx.dispatch_typed_action(WorkspaceAction::Tab(action)))
        .finish();
        named.wrap(button).finish()
    } else {
        badge.unwrap_or_else(|| Empty::new().finish())
    };

    ConstrainedBox::new(inner)
        .with_width(CLOSE_BUTTON_SIZE)
        .with_height(CLOSE_BUTTON_SIZE)
        .finish()
}
