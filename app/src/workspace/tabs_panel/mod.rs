//! The vertical tabs panel: a 248px column down the left of the window.
//!
//! Crook's layout, and the one place its defaults deliberately differ from
//! Warp's: the tabs are in a panel and the header holds none of them. Warp
//! makes this a setting and a strip along the top the other half of a
//! mutually exclusive pair; here it is the window, and there is no state in
//! which the header carries tab items at all — which is exactly what Warp's
//! early return at `view.rs:20916` does when its panel is on.
//!
//! Top to bottom: the search box, the list, the `+` in the space the list
//! leaves, and the row of buttons that says what the list is. Warp keeps its
//! search field in a control bar over the top of all that, with a gear and a
//! `+` at the right of it; Crook has no such bar. The gear is gone — the menu
//! it opened is about the list, so the list's own secondary press opens it —
//! and the `+` is at the foot of the list, which is where Warp's *browser*
//! puts it. What was left of the bar was an empty strip, and an empty strip
//! is chrome that says nothing. See [`controls`].
//!
//! The one thing that could not go with it is the corner: on a
//! client-decorated macOS window the window's own controls are painted over
//! the top-left of the panel. [`title_strip`] is that reservation and nothing
//! else, and it is drawn only where something is painted over it.
//!
//! # Granularity is two changes, not one
//!
//! `View as` decides *how many rows a tab produces* and *what chrome wraps
//! them*, and the two are unrelated. Both halves are real in Crook now that a
//! tab holds a [`PaneGroup`](crate::tab::PaneGroup): a four-way split shows
//! four rows in `Panes` and one in `Tabs`.
//!
//! The chrome inverts between them, and getting only the row count right
//! leaves the panel looking wrong in both modes:
//!
//! | | `Panes` | `Tabs` |
//! |---|---|---|
//! | tab container | 8px inset, no border, no gaps | no inset, no border, 4px gaps |
//! | group header | when the tab holds more than one pane | never |
//! | list column | no padding, no spacing | `uniform(8).with_top(0)`, spacing 4 |
//! | hover card | the row's own pane | every pane of the tab, one section each |
//!
//! That last row is the one that is easy to leave out. `Tabs` drops a tab's
//! other panes from the list with no count and no expander, so the card is the
//! only place they appear — which is why the target follows the granularity
//! rather than the row.
//!
//! # A list longer than the panel
//!
//! It scrolls. That is one line here and it was not free: until
//! `crookui_core` grew a [`Scrollable`], this list was a [`Clipped`] with a
//! hard ceiling — in the 1024x640 window Crook opens, eight tabs in the
//! default combination and six at the other extreme, with every tab past that
//! drawn, clipped away, and unclickable. (Eight and six rather than the nine
//! and seven they were before the row of section buttons took a strip off the
//! bottom of the list; the `+` under it and the control bar that went from
//! over it have since cancelled each other out to within a row.)
//!
//! [`Scrollable`] keeps the half of [`Clipped`] that mattered — a row that
//! overflows is neither painted over the body nor hit-tested there — and adds
//! the wheel.
//!
//! It also scrolls to the row a selection lands on, which is what Warp does
//! and what `cmd-alt-left/right` — `ctrl-pageup/pagedown` off macOS — needs to
//! be usable at all. A `Scrollable` can be told to scroll to an offset and
//! cannot be asked where a particular child is, and the rows are not a fixed
//! height anyway: the density changes them, the granularity changes how many
//! there are, and a group header sits above each tab's. So the rows write down
//! where they were painted, in [`geometry`], and the workspace reads the one
//! it needs. The offsets are the *last* frame's, which is right: rows do not
//! move when a selection does.

use crookui_core::elements::{Padding, Paragraph};
use crookui_core::fonts::FamilyId;
use crookui_core::prelude::*;

use crookui_core::elements::MouseStateHandle;

use std::collections::HashMap;

use crate::plugins::tabs::GroupRollup;
use crate::settings::Granularity;
use crate::tab::{AgentStatus, Block, GroupId, PaneId, Tab, TabAction, TabId};
use crate::theme::theme;

use super::action::WorkspaceAction;
use super::controls;
use super::settings_page::search::Query;
use super::title_bar;
use super::view::Workspace;

pub(crate) mod drag;
pub(crate) mod edge;
pub(super) mod geometry;
mod rail;
mod row;
pub(crate) mod search;

#[cfg(test)]
pub(super) use row::unread_count_label;
#[cfg(test)]
pub(super) use row::waiting_wash;

/// How wide the panel is until its edge is dragged. See [`edge`].
pub(super) const PANEL_WIDTH: f32 = crate::settings::DEFAULT_TABS_PANEL_WIDTH;

/// The narrowest the edge can be dragged to: a row still has room for its
/// mark, a few words of its name and its close button.
const MIN_PANEL_WIDTH: f32 = 180.;

/// The widest it can be dragged to. Warp stops at half the window; a fixed
/// stop keeps the width a person chose the same in every window, and the
/// work beside it a terminal and not a margin.
const MAX_PANEL_WIDTH: f32 = 520.;

/// A width the panel can be drawn at: `width` held between the stops, and
/// the default for one that is not a number at all.
pub(super) fn panel_width(width: f32) -> f32 {
    if width.is_finite() {
        width.clamp(MIN_PANEL_WIDTH, MAX_PANEL_WIDTH)
    } else {
        PANEL_WIDTH
    }
}

/// The least width the work beside the docked columns is left before the
/// columns stop docking and fold away: twice the panel's default width.
///
/// Measured from what the columns are for. The work is panes side by side,
/// and two panes each as wide as the default panel — about thirty columns of
/// monospace apiece, enough for a title and a short prompt — is the least
/// that still reads as a split rather than as two slivers. At the default
/// width that puts the fold at 744 logical pixels: a 640-wide window folds,
/// where it used to give the tabs 39% of itself and each of its two panes
/// under 200 pixels, and the default 1024 never does. Nor does 1024 at any
/// width the edge can be dragged to, since the widest ([`MAX_PANEL_WIDTH`])
/// plus this is still short of it.
///
/// A width rather than a fraction of the window because what runs out is
/// room for text, which is counted in pixels whatever the window is.
pub(super) const LEAST_WORK_WIDTH: f32 = 2. * PANEL_WIDTH;

/// Whether a window `window_width` wide is too narrow to dock a tabs panel
/// `panel_width` wide beside its work. See [`LEAST_WORK_WIDTH`].
///
/// A window that has not been laid out yet — a test, the first moment of a
/// headless picture — measures nothing, and nothing is too narrow: the
/// columns dock as they always did until there is a width to say otherwise.
pub(super) fn window_is_narrow(window_width: f32, panel_width: f32) -> bool {
    window_width >= 1. && window_width - panel_width < LEAST_WORK_WIDTH
}

/// How much of the top of the panel the window's own controls have taken.
///
/// See [`title_strip`]. The number is the control bar's own: it is the room
/// macOS's traffic lights have been drawn in for as long as the panel has had
/// a bar, and a smaller one would move them against a window that has not
/// changed.
pub(crate) const TITLE_STRIP_HEIGHT: f32 = 32.;

/// Warp's `GROUP_HORIZONTAL_PADDING`, inset either side of a `Panes` tab.
const GROUP_HORIZONTAL_PADDING: f32 = 8.;

/// Warp's `GROUP_BODY_BOTTOM_PADDING`.
const GROUP_BODY_BOTTOM_PADDING: f32 = 8.;

/// Warp's `GROUP_HEADER_VERTICAL_PADDING`.
const GROUP_HEADER_VERTICAL_PADDING: f32 = 4.;

/// Warp's `GROUP_ITEM_SPACING`, between the rows inside one `Panes` tab.
const GROUP_ITEM_SPACING: f32 = 4.;

/// Warp's `TABS_MODE_ITEM_SPACING`, between tabs in `Tabs` granularity.
const TABS_MODE_ITEM_SPACING: f32 = 4.;

/// The group header's text size. The caption, like the `Compact` subtitle and
/// the metadata line, and unlike everything else in a row.
///
/// Warp sets all three at ten. Crook sets them at eleven, the chrome's one
/// secondary size, because ten was judged in review to be too small to read.
const GROUP_HEADER_SIZE: f32 = crate::style::text::CAPTION;

/// Warp's `TAB_GROUP_MEMBER_INDENT`: how far a group's members sit in from its
/// heading.
///
/// The whole of what says they are its members. Warp also has a colour per
/// group and Crook does not, so this carries the meaning on its own — which is
/// why it is an indent a person can see rather than the four pixels that would
/// read as a rounding error.
const MEMBER_INDENT: f32 = 12.;

/// The radius a group's card takes in `Tabs` granularity, where a tab is a
/// card too. Warp's `ROW_CORNER_RADIUS`, which is the rows' own.
const GROUP_RADIUS: f32 = crate::style::radius::SMALL;

/// The heading's own name line, which is a row's title size rather than the
/// caption of the line under it.
const HEADING_SIZE: f32 = crate::style::text::BODY;

/// Warp's `TAB_GROUP_ICON_SIZE`: the chevron that says which way the group
/// folds.
const HEADING_ICON_SIZE: f32 = 16.;

/// The square it is centred in: a row's leading icon, so the heading's name
/// starts somewhere near the column its members' names are in. Warp's
/// `VERTICAL_TABS_ICON_SIZE`.
const HEADING_ICON_SLOT: f32 = 24.;

/// The gap between that slot and the name. Warp's `ICON_WITH_STATUS_GAP`,
/// which is the gap on a row.
const HEADING_ICON_GAP: f32 = 8.;

/// The padding around the empty state, and the size it is set in.
const EMPTY_STATE_PADDING: f32 = 12.;

/// What the sidebar's first button says and draws.
///
/// The window's own section, and the only one no plugin contributes: the tabs
/// are what Crook is, not a thing that was added to it.
///
/// It says `Sessions` and not `Agents` because the button names what the list
/// holds, and a tab is as often a plain shell as an agent — the agent is what
/// a session *may* be running, not what every row of the list is. `Agents`
/// named the ambition; a person opening a terminal to run `git log` in it
/// would have to read past that name to find their own window. `Tabs` was the
/// other candidate and is worse: the panel already spends `Tabs` on a
/// granularity — `View as: Tabs` against `Panes` — and one word for the
/// section and for one of the two shapes it can take is a word that has
/// stopped saying which.
const SESSIONS_SECTION_TITLE: &str = "Sessions";
/// See [`SESSIONS_SECTION_TITLE`].
const SESSIONS_ICON: Lucide = Lucide::LayoutGrid;

/// The inset around the row of section buttons.
const SECTION_BAR_PADDING: f32 = 8.;

/// The icon in one of them, and the name under it.
const SECTION_ICON_SIZE: f32 = 18.;
/// See [`SECTION_ICON_SIZE`].
const SECTION_LABEL_SIZE: f32 = crate::style::text::CAPTION;

/// The whole panel: whatever the chosen section puts in it, the row of buttons
/// that chooses, and — only where the window's own controls are painted over
/// this corner — the strip that reserves them room.
///
/// `body` is the section's own — the tab list when the tabs are showing, and
/// the section's sidebar otherwise. It is handed in rather than built here
/// because the window builds it and its other half together: see
/// [`SidebarSection`](crate::plugin::SidebarSection).
pub(super) fn render(workspace: &Workspace, body: Box<dyn Element>) -> Box<dyn Element> {
    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Max)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);

    if let Some(strip) = title_strip(workspace) {
        column.add_child(strip);
    }

    // Only over the tabs, because it filters the tabs. Every other section
    // brings its own search where it needs one — the settings rail has one at
    // the top of the very same column — and a second box above it, filtering a
    // list that is not on screen, would be two boxes and one meaning.
    if workspace.panel_search_is_showing() {
        column.add_child(search::render(workspace));
    }

    column.add_child(Expanded::new(1., body).finish());
    column.add_child(sections(workspace));

    let width = workspace.tabs_panel_width();
    let panel = ConstrainedBox::new(
        Container::new(column.finish())
            .with_background_color(theme().surface)
            .with_border(Border::right(1.).with_border_color(theme().border))
            .finish(),
    )
    .with_width(width)
    .finish();
    Box::new(edge::PanelEdge::new(
        panel,
        width,
        workspace.panel_resize().clone(),
    ))
}

/// The tab list, scrolling inside whatever the search box left it, and the
/// space under it, which is a button.
///
/// The word that does the work is [`Shrinkable`]. The list is a loose flex
/// child, so it may use up to its share and is free to be smaller: a list of
/// three tabs measures three tabs tall, and the `+` lands directly under the
/// last of them with the room below left as room. Tight, the scroll area would
/// always be the full height of the panel and the `+` would be pinned to its
/// foot — a button at the bottom of a column rather than the end of a list.
///
/// The `+` is a height of its own rather than the remainder, and it has to be:
/// nothing inside a [`Scrollable`] can take "the remainder", because the
/// content is laid out against an infinite axis — which is what stops a
/// two-row list from measuring a viewport tall and scrolling — and a flexible
/// child of an infinite axis is a debug assertion. Out here the axis is real,
/// but the room under the band is not the band's either: see
/// [`controls`] for why the button is a band and not the
/// column.
pub(super) fn tab_list(workspace: &Workspace, app: &AppContext) -> Box<dyn Element> {
    let scroller = Scrollable::new(
        workspace.panel_scroll(),
        // Inside the scrollable and outside every row, which is what makes a
        // row's offset measurable from the content rather than from the
        // window.
        geometry::Content::new(
            workspace.panel_rows(),
            // Outside every row and inside the scrollable, for the reason the
            // content wrapper is: the rows record their boxes against it.
            drag::Frame::new(workspace.panel_drag(), list(workspace, app)).finish(),
        )
        .finish(),
    )
    .with_scrollbar(theme().overlay_3)
    .finish();

    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Max)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
        .with_child(Shrinkable::new(1., scroller).finish())
        .with_child(controls::new_tab_area(workspace));
    if let Some(problem) = workspace.session_problem() {
        column.add_child(not_remembered(problem, workspace.fonts().ui));
    }

    controls::options_ground(workspace, column.finish())
}

/// What the panel says while the tabs in it are not being written to the
/// session file.
///
/// Under the list, because the list is what will not be back: a save that
/// failed used to be a line in the log and nothing on screen, and the next
/// launch opened empty with nobody told why. The sentence names the file
/// that refused and what the system said about it, the way the settings
/// page's own does.
fn not_remembered(problem: &str, ui: FamilyId) -> Box<dyn Element> {
    Container::new(
        Paragraph::new(
            format!("These tabs are not being remembered for next time: {problem}."),
            ui,
            crate::style::text::CAPTION,
        )
        .with_color(theme().usage_critical)
        .with_line_height_ratio(1.4)
        // The long word in the sentence is a path, known by what it ends in.
        .with_cut(Cut::Start)
        .finish(),
    )
    .with_uniform_padding(EMPTY_STATE_PADDING)
    .finish()
}

/// The row of buttons at the foot of the panel.
///
/// Telegram's shape, and the reason is Telegram's: one column, and what is in
/// it is chosen by a short row of buttons at the bottom rather than by
/// navigating away from it. They are not tabs and are not drawn as tabs —
/// there is no strip, no separators, no bar and no rule above them — because
/// what they switch is the whole window and a tab does not do that. The panel
/// already ends where the window does; a line saying so again only cuts the
/// column in two.
///
/// The first is the window's own and every other comes from a plugin, in the
/// order the sections were contributed. A build with the settings plugin
/// switched off has one button, which is correct: there is nowhere else to go.
fn sections(workspace: &Workspace) -> Box<dyn Element> {
    let showing = workspace.showing_section();
    let mut row = Flex::row()
        .with_main_axis_size(MainAxisSize::Max)
        .with_cross_axis_alignment(CrossAxisAlignment::Center)
        .with_main_axis_alignment(MainAxisAlignment::SpaceEvenly)
        .with_child(button(
            workspace,
            None,
            SESSIONS_SECTION_TITLE,
            SESSIONS_ICON,
            showing.is_none(),
        ));

    for (id, title, icon) in workspace.host().sidebar_sections() {
        row.add_child(button(
            workspace,
            Some(id),
            &title,
            icon,
            showing == Some(id),
        ));
    }

    Container::new(row.finish())
        .with_padding(Padding {
            top: SECTION_BAR_PADDING,
            bottom: SECTION_BAR_PADDING,
            left: SECTION_BAR_PADDING,
            right: SECTION_BAR_PADDING,
        })
        .finish()
}

/// How wide the dot on a marked section button is.
const SECTION_MARK: f32 = 6.;

/// One of those buttons: an icon with its name under it.
fn button(
    workspace: &Workspace,
    section: Option<crate::plugin::SectionId>,
    title: &str,
    icon: Lucide,
    chosen: bool,
) -> Box<dyn Element> {
    let key = match section {
        Some(id) => workspace
            .host()
            .sidebar_section_key(id)
            .unwrap_or_default()
            .to_owned(),
        None => "tabs".to_owned(),
    };
    let state = workspace.section_button(&key);
    let label = title.to_owned();
    // A dot on the settings button while a check has found a newer Crook: the
    // About page is where that check was made and where the Update button is,
    // so the mark goes on the way back to it. Keyed on the section that holds
    // that page rather than on a flag a section could set, because one window
    // has one thing to say here and inventing a per-section channel for it
    // would be a mechanism with one user.
    let marked = key.starts_with("crook/settings/") && workspace.newer_release().is_some();

    Hoverable::new(state, move |mouse| {
        // Three states and only two colours: the chosen one is lit, and
        // hovering an unchosen one lifts it towards being lit. A background
        // as well would make this a row of tabs, which is the one thing it
        // must not read as.
        let color = if chosen {
            theme().accent
        } else if mouse.is_hovered() {
            theme().text_primary
        } else {
            theme().text_muted
        };

        Container::new(
            Flex::column()
                .with_main_axis_size(MainAxisSize::Min)
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_child(match marked {
                    true => marked_icon(icon, color),
                    false => Icon::new(icon, SECTION_ICON_SIZE)
                        .with_color(color)
                        .finish(),
                })
                .with_child(
                    Container::new(
                        Text::new(label.clone(), workspace.fonts().ui, SECTION_LABEL_SIZE)
                            .with_color(color)
                            .finish(),
                    )
                    .with_margin_top(3.)
                    .finish(),
                )
                .finish(),
        )
        .with_horizontal_padding(10.)
        .with_vertical_padding(4.)
        .finish()
    })
    .on_click(move |_, ctx, _| ctx.dispatch_typed_action(WorkspaceAction::ShowSection(section)))
    .finish()
}

/// The section's icon with a dot on its top-right corner.
///
/// The accent, at the size the plugins list draws its running dot, hanging
/// half off the corner so that the icon itself is not redrawn smaller to make
/// room for it — a row of buttons whose icons changed size when one of them
/// had something to say would be a row that moved.
fn marked_icon(icon: Lucide, color: Color) -> Box<dyn Element> {
    let mut stack = Stack::new().with_child(
        Icon::new(icon, SECTION_ICON_SIZE)
            .with_color(color)
            .finish(),
    );
    stack.add_anchored_overlay_child(
        ConstrainedBox::new(
            Container::new(Empty::new().finish())
                .with_background_color(theme().accent)
                .with_corner_radius(CornerRadius::with_all(Radius::Pixels(SECTION_MARK / 2.)))
                .finish(),
        )
        .with_width(SECTION_MARK)
        .with_height(SECTION_MARK)
        .finish(),
        AnchorTo {
            parent: Corner::TopRight,
            child: Corner::TopRight,
            offset: vec2f(SECTION_MARK / 3., -SECTION_MARK / 3.),
            keep_on_screen: false,
            keep_clear_of_parent: false,
            flip_to_fit: false,
        },
    );
    stack.finish()
}

/// The room the window's own controls have already taken at the top of the
/// panel, and the surface that corner of the window is picked up by.
///
/// This is all that is left of the control bar. The bar was thirty-two pixels
/// of chrome holding a gear and a `+`; the gear is gone and the `+` is at the
/// foot of the list, and the one thing that could not go with them is the
/// corner itself — on a client-decorated macOS window AppKit paints the
/// traffic lights over these pixels, so the panel's first row has to start
/// below them, and something has to be left to pick that end of the window up
/// by.
///
/// [`LayoutInsets::panel_left`](crate::platform_insets::LayoutInsets) is
/// nonzero in exactly that case and in no other, which is why it decides
/// whether this row exists at all rather than merely how wide it is. On
/// Windows and Linux, and on macOS in fullscreen where the lights are moved
/// away, there is nothing here and the panel starts with its search box —
/// which is what taking the bar out means everywhere it can be taken out.
fn title_strip(workspace: &Workspace) -> Option<Box<dyn Element>> {
    if workspace.window_insets().panel_left == 0. {
        return None;
    }

    Some(title_bar::draggable(
        workspace,
        ConstrainedBox::new(Empty::new().finish())
            .with_height(TITLE_STRIP_HEIGHT)
            .finish(),
    ))
}

/// The tabs the search left, gathered into blocks and wrapped in whichever
/// chrome the granularity asks for.
///
/// A block is a group with its members, or a tab that is in no group — see
/// [`TabStrip::blocks`](crate::tab::TabStrip::blocks). Walking those rather
/// than the tabs is what makes the heading and its members one element instead
/// of a run of rows that happen to be adjacent, and it is the only reason the
/// panel can draw a fold at all.
fn list(workspace: &Workspace, app: &AppContext) -> Box<dyn Element> {
    let granularity = workspace.options().granularity;
    let query = workspace.panel_search().query();
    let rows = rows_by_tab(workspace, app, &query, granularity);

    if rows.is_empty() {
        // Reachable exactly one way, and it is the search: the strip refuses
        // to empty itself and closes the window instead, which is why the
        // empty state says what the filter did rather than what a panel with
        // no tabs would say. Warp's panel is empty in the same one case.
        return empty_state(workspace.fonts().ui, &query);
    }

    let blocks = blocks_of(workspace, rows);

    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);

    for block in blocks {
        match block.group {
            Some(group) => {
                column.add_child(group_block(workspace, group, &block.tabs, app));
            }
            None => {
                for (tab, panes) in &block.tabs {
                    column.add_child(tab_block(workspace, *tab, panes, None, app));
                }
            }
        }
    }

    match granularity {
        // No spacing and no padding: in `Panes` a tab is a block rather than
        // a card, and the background a tab lights up with is what separates it
        // from its neighbours.
        Granularity::Panes => column.finish(),
        Granularity::Tabs => Container::new(column.with_spacing(TABS_MODE_ITEM_SPACING).finish())
            .with_padding(Padding {
                top: 0.,
                left: GROUP_HORIZONTAL_PADDING,
                bottom: GROUP_HORIZONTAL_PADDING,
                right: GROUP_HORIZONTAL_PADDING,
            })
            .finish(),
    }
}

/// One block of the panel: a group with the rows that survived the search, or
/// a single ungrouped tab.
struct PanelBlock {
    group: Option<GroupId>,
    tabs: Vec<(TabId, Vec<PaneId>)>,
}

/// The surviving rows, gathered into the blocks the strip says they form.
///
/// The strip is asked rather than the rows re-walked, so the panel's idea of
/// what is grouped is the strip's idea and there is no second rule here to
/// disagree with it. A group whose every member the search filtered away
/// produces no block at all: a heading over nothing is a claim that there is
/// something under it.
fn blocks_of(workspace: &Workspace, rows: Vec<(TabId, Vec<PaneId>)>) -> Vec<PanelBlock> {
    associate(workspace.tabs().blocks(), rows)
}

/// Gathers `rows` into `blocks` in one pass over each.
///
/// The strip emits one block per ungrouped tab, so re-finding each block's
/// members in `rows` by a linear scan was quadratic in the tab count — paid
/// every frame the panel is drawn, which is every frame the default sidebar is
/// up. `rows` is owned, so it becomes a lookup once and each member is *moved*
/// out of it rather than scanned for and cloned: one pass, no per-frame
/// allocation of a row that was already built.
///
/// Each tab appears in exactly one block (the strip's contiguity invariant) and
/// once in `rows`, so removing a member as it is placed cannot lose or double
/// one, and a member the search filtered out of `rows` is simply absent — the
/// block it was the only member of produces nothing, as before.
fn associate(blocks: Vec<Block>, rows: Vec<(TabId, Vec<PaneId>)>) -> Vec<PanelBlock> {
    let mut by_tab: HashMap<TabId, Vec<PaneId>> = rows.into_iter().collect();
    blocks
        .into_iter()
        .filter_map(|block| {
            let tabs: Vec<(TabId, Vec<PaneId>)> = block
                .tabs
                .iter()
                .filter_map(|tab| by_tab.remove(tab).map(|panes| (*tab, panes)))
                .collect();
            (!tabs.is_empty()).then_some(PanelBlock {
                group: block.group,
                tabs,
            })
        })
        .collect()
}

/// One tab, at whichever granularity, as a thing that can be picked up.
///
/// The two granularities draw a tab differently enough to be two functions —
/// see [`panes_tab`] and [`tabs_tab`] — and they are picked up identically,
/// which is why the grip goes on out here.
fn tab_block(
    workspace: &Workspace,
    tab: TabId,
    panes: &[PaneId],
    group: Option<GroupId>,
    app: &AppContext,
) -> Box<dyn Element> {
    let Some(chrome) = workspace.tab_chrome(tab) else {
        log::error!("tab {tab:?} has no interaction state and was skipped");
        return Empty::new().finish();
    };

    let element = match workspace.options().granularity {
        Granularity::Panes => panes_tab(workspace, tab, panes, group.is_some(), app),
        Granularity::Tabs => tabs_tab(workspace, tab, panes, app),
    };

    carried_hole(
        workspace,
        drag::Carried::Tab(tab),
        drag::Handle::new(
            drag::Grip::Tab { tab, group },
            workspace.panel_drag(),
            chrome.container.clone(),
            carried_plate(workspace, drag::Carried::Tab(tab), element),
        )
        .finish(),
    )
}

/// A group: its heading, and its members under it unless it is folded away.
///
/// The container is Warp's `render_grouped_tab_container`, with the members
/// indented past it so that "these belong together" is said by the indent
/// rather than by a colour. A member skips its own outer chrome because the
/// group is already providing it; that is Warp's
/// `uses_outer_group_container = !in_tab_group && …`.
///
/// The indent belongs to [`rail`], which draws in it: the gap Warp leaves
/// empty carries the stem and the elbows that say which heading these rows are
/// under, and nothing moved to make room for them.
fn group_block(
    workspace: &Workspace,
    group: GroupId,
    members: &[(TabId, Vec<PaneId>)],
    app: &AppContext,
) -> Box<dyn Element> {
    let Some(data) = workspace.tabs().group(group) else {
        log::error!("group {group:?} came from `blocks` and is not in the strip");
        return Empty::new().finish();
    };
    let Some(chrome) = workspace.group_chrome(group) else {
        log::error!("group {group:?} has no interaction state and was skipped");
        return Empty::new().finish();
    };
    let Some(first) = members.first().map(|(tab, _)| *tab) else {
        log::error!("group {group:?} came from `blocks` with no members and was skipped");
        return Empty::new().finish();
    };
    let granularity = workspace.options().granularity;
    let collapsed = data.is_collapsed();
    let holds_the_active_tab = members
        .iter()
        .any(|(tab, _)| workspace.tabs().is_active(*tab));
    // Whether or not it is folded, which is herdr's shape: a heading that
    // says what the worst of the work under it is doing is the line a person
    // reads when they are looking for the group rather than at it, and an
    // open group's own rows are eight of them. It was folded-only while the
    // mark was standing in for rows nobody could see.
    let rollup = crate::plugins::tabs::group_rollup(workspace, group);

    // Counted off the strip, not off the rows under the heading: the rows are
    // the ones the search left, and the × on the heading closes the group.
    let all = workspace.tabs().members(group).count();
    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
        .with_child(
            // Where it was drawn is written down as a row's is, because the
            // mark on it breathes for a member that is running, and a breath
            // scrolled out of the panel is one nobody sees.
            geometry::Tracked::heading(
                group,
                workspace.panel_rows(),
                heading(
                    workspace,
                    group,
                    data.name(),
                    heading_line(
                        base_branch(workspace, members, app).as_deref(),
                        Count {
                            shown: members.len(),
                            all,
                        },
                    ),
                    collapsed,
                    rollup,
                ),
            )
            .finish(),
        );

    if !collapsed {
        let spacing = match granularity {
            Granularity::Panes => 0.,
            Granularity::Tabs => TABS_MODE_ITEM_SPACING,
        };
        let mut rows = Flex::column()
            .with_main_axis_size(MainAxisSize::Min)
            .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
            .with_spacing(spacing);

        let last = members.len() - 1;
        for (index, (tab, panes)) in members.iter().enumerate() {
            let names_itself = workspace.tabs().get(*tab).is_some_and(shows_group_header);
            rows.add_child(
                rail::Rail::new(
                    tab_block(workspace, *tab, panes, Some(group), app),
                    rail::meets(granularity, names_itself),
                    (index < last).then_some(spacing),
                )
                .finish(),
            );
        }

        column.add_child(
            Container::new(rows.finish())
                .with_padding(Padding {
                    top: 0.,
                    // The indent is the rail's: a gutter one element draws in
                    // and another reserves is two numbers that have to agree.
                    left: 0.,
                    bottom: GROUP_BODY_BOTTOM_PADDING,
                    right: 0.,
                })
                .finish(),
        );
    }

    let column = column.finish();
    let heading_state = chrome.container.clone();
    // The heading's own state, not the block's: the heading is what carries a
    // click, so it is the press a gesture that turned into a drag has to take
    // back. See [`drag::Handle::new`].
    let grip_state = chrome.heading.clone();

    // The wash goes on the block and not on the heading inside it because a
    // folded block *is* its heading — the same box, wearing the block's own
    // corners — and a second box washed inside the first would poke its
    // square corners past the card's round ones under `Tabs`. It outranks
    // the lift the active tab gives the block, as a waiting row's wash is
    // painted over its tab's lifted container: the person is in one member
    // of this group and another is asking, and a plain lift says nothing.
    // Folded only, unlike the mark beside the name: the wash is what a
    // waiting *row* wears, and an open group's waiting row is wearing it two
    // lines below a heading that would be wearing it too.
    let waiting = collapsed && rollup.is_some_and(|rollup| rollup.waiting);
    let block = Hoverable::new(heading_state, move |mouse| {
        let container = Container::new(column).with_background_color(if mouse.is_hovered() {
            theme().overlay_1
        } else if waiting {
            row::waiting_wash()
        } else if holds_the_active_tab {
            theme().overlay_1
        } else {
            Color::TRANSPARENT
        });

        match granularity {
            // The chrome a tab wears in this mode, one level up: a plain
            // fill rather than a card, so the list still has no gaps in it.
            Granularity::Panes => container.finish(),
            Granularity::Tabs => container
                .with_corner_radius(CornerRadius::with_all(Radius::Pixels(GROUP_RADIUS)))
                .finish(),
        }
    })
    .finish();

    // Around the whole block rather than around its heading, which is Warp's
    // `Draggable` at `vertical_tabs.rs:3189` and is what makes a group carried
    // by its heading *look* carried: the thing that follows the pointer is the
    // block a person picked up, members and all. A press on a member still
    // belongs to the member — its own handle notes the press second — so the
    // two grips do not fight over one gesture.
    //
    // Including when the member is the only one. Warp takes the handle off a
    // sole member so that the block moves instead, "rather than orphaning it";
    // here that would leave a group of one with no way out of it at all, since
    // Crook has no menu that dissolves a group and closing its tab is not the
    // same thing. Dragging the last row out of a group and watching the
    // heading go with it is the gesture that says "these two are not one piece
    // of work after all", and it is the same gesture that made the group.
    carried_hole(
        workspace,
        drag::Carried::Group(group),
        drag::Handle::new(
            drag::Grip::Group {
                group,
                first,
                collapsed,
            },
            workspace.panel_drag(),
            grip_state,
            carried_plate(workspace, drag::Carried::Group(group), block),
        )
        .finish(),
    )
}

/// The hole a carried box leaves in the list.
///
/// Warp's ghost slot: while the row is painted at the pointer, the room it was
/// taking stays taken and is washed, so the list shows the slot the row will
/// drop into instead of closing up behind it. It is the only thing besides the
/// row's own movement that a drag draws.
///
/// A shade darker than Warp's, which uses the same 5% wash a hovered row
/// wears. Crook's group container wears that wash too — whenever it is hovered
/// *or* holds the active tab, which is most of the time a person is dragging
/// inside one — and 5% over 5% is a hole nobody can find. This is the shade a
/// selected row wears, on a box with no text in it, which is not a thing that
/// can be mistaken for a row.
fn carried_hole(
    workspace: &Workspace,
    carried: drag::Carried,
    element: Box<dyn Element>,
) -> Box<dyn Element> {
    if workspace.panel_drag().carrying() != Some(carried) {
        return element;
    }
    Container::new(element)
        .with_background_color(theme().overlay_2)
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(GROUP_RADIUS)))
        .finish()
}

/// The ground a carried box is drawn on while it is in the air.
///
/// A row wears no background of its own until it is hovered, and then a five
/// percent wash — which is a row you can see the panel through, and that is
/// exactly right for a row lying in a list and exactly wrong for one held
/// above it. Painted over the rows it is passing, the two sets of words land
/// on top of each other and the picture reads as a fault rather than as a
/// thing being carried.
///
/// So the box gets the panel's own surface under it for the duration: opaque,
/// and the same colour the row would be lying on, so what is carried looks
/// like what was picked up. Warp leaves its row translucent and lives with the
/// double exposure; this is one of the two places worth diverging.
fn carried_plate(
    workspace: &Workspace,
    carried: drag::Carried,
    element: Box<dyn Element>,
) -> Box<dyn Element> {
    if workspace.panel_drag().carrying() != Some(carried) {
        return element;
    }
    Container::new(element)
        .with_background_color(theme().surface)
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(GROUP_RADIUS)))
        .finish()
}

/// How many tabs a group's heading speaks for: the ones in the group, and the
/// ones of those the search left under the heading.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Count {
    shown: usize,
    all: usize,
}

impl Count {
    /// The heading's count, as it is printed.
    ///
    /// The group's size, whatever the search left of it, because the × beside
    /// the count closes the group and the count is what says how much that
    /// is. A search that hid some says so — "1 of 2 tabs" — rather than
    /// printing the one row as if the group were one tab.
    fn label(self) -> String {
        let all = if self.all == 1 {
            "1 tab".to_owned()
        } else {
            format!("{} tabs", self.all)
        };
        if self.shown < self.all {
            format!("{} of {all}", self.shown)
        } else {
            all
        }
    }
}

/// The branch the group was cut from, if the checkout it was cut from is
/// still one of its members.
///
/// A group is one repository in several checkouts, and every member's row
/// already says which branch it is on. The one no row says is the branch they
/// all came from — the member that is not a linked worktree — which is the
/// line herdr puts under a repository's name and the one fact about a group
/// that cannot be read off the rows under it.
///
/// `None` once that checkout has been closed, and until the background gather
/// has answered for it: the heading then goes back to counting, which is what
/// it always did.
fn base_branch(
    workspace: &Workspace,
    members: &[(TabId, Vec<PaneId>)],
    app: &AppContext,
) -> Option<String> {
    members
        .iter()
        .filter_map(|(_, panes)| panes.first())
        .filter_map(|pane| workspace.tabs().pane(*pane))
        .find_map(|pane| {
            let facts = workspace.git_facts(pane.session(), app)?;
            let branch = facts.branch.as_ref()?;
            (!facts.worktree).then(|| branch.label().to_owned())
        })
}

/// What a heading says under the group's name.
///
/// The branch, whenever there is one: a heading that repeated the count of
/// rows a person can already see was spending its one line on arithmetic.
///
/// A search that has hidden some of those rows takes the line back, because
/// then the count is the half a person *cannot* see — the × beside it closes
/// every tab in the group, and "1 of 2 tabs" is what says how much that is.
fn heading_line(branch: Option<&str>, count: Count) -> String {
    match branch {
        Some(branch) if count.shown == count.all => branch.to_owned(),
        _ => count.label(),
    }
}

/// A group's heading: a chevron saying which way it folds, its name, and the
/// line under it.
///
/// Clicking it folds the group away and back — Warp's, and the gesture every
/// disclosure in every sidebar has. The close button beside it closes every
/// tab in the group, which is the only way to put a group down in one gesture
/// once the tabs inside it are the work rather than the panes.
///
/// `line` is what goes under the name — see [`heading_line`] — and `rollup`
/// is the worst of the members. The mark the rollup puts before the name is
/// the host's own — the disc, or the glyph the setting asks for — and an idle
/// group gets none, so a heading with nothing to report looks as it did
/// before there was anything to roll up.
fn heading(
    workspace: &Workspace,
    group: GroupId,
    name: &str,
    line: String,
    collapsed: bool,
    rollup: Option<GroupRollup>,
) -> Box<dyn Element> {
    let Some(chrome) = workspace.group_chrome(group) else {
        return Empty::new().finish();
    };
    let ui = workspace.fonts().ui;
    let name = name.to_owned();
    let close = chrome.close.clone();
    let guard = chrome.close.clone();
    let close_named = workspace.named(row::CLOSE_GROUP_TIP.of(group), "Close group", None);
    let mark = rollup
        .map(|rollup| rollup.status)
        .filter(|status| *status != AgentStatus::Idle)
        .map(|status| crate::plugins::tabs::status_mark(workspace, status));
    // Folded only, as the wash is: an open group's unread rows wear their
    // own badges a line below, and a heading that counted them as well
    // would be saying each of them twice.
    let unread = rollup
        .map(|rollup| rollup.unread)
        .filter(|unread| collapsed && *unread > 0);

    Hoverable::new(chrome.heading.clone(), move |mouse| {
        let hovered = mouse.is_hovered();
        let mut row = Flex::row()
            .with_main_axis_size(MainAxisSize::Max)
            .with_cross_axis_alignment(CrossAxisAlignment::Center)
            .with_spacing(HEADING_ICON_GAP)
            .with_child(
                // Centred in a slot the size of a row's leading icon, which
                // is Warp's line for Warp's reason: it is what brings the
                // name on the heading into something like the column its
                // members' names are in.
                ConstrainedBox::new(
                    Align::new(
                        Icon::new(
                            if collapsed {
                                Lucide::ChevronRight
                            } else {
                                Lucide::ChevronDown
                            },
                            HEADING_ICON_SIZE,
                        )
                        .with_color(if hovered {
                            theme().text_primary
                        } else {
                            theme().text_muted
                        })
                        .finish(),
                    )
                    .finish(),
                )
                .with_width(HEADING_ICON_SLOT)
                .with_height(HEADING_ICON_SLOT)
                .finish(),
            );
        // Between the chevron and the name, where a row's own mark sits
        // before its title, and nowhere when there is nothing to say: the
        // name moves right by one mark while the group needs a look and
        // back when it does not, which is the same thing the wash does.
        if let Some(mark) = mark {
            row.add_child(mark);
        }
        Container::new(
            row.with_child(
                Expanded::new(
                    1.,
                    Flex::column()
                        .with_main_axis_size(MainAxisSize::Min)
                        .with_cross_axis_alignment(CrossAxisAlignment::Start)
                        .with_child(
                            Text::new(name.clone(), ui, HEADING_SIZE)
                                .with_color(theme().text_primary)
                                .finish(),
                        )
                        .with_child(
                            Text::new(line.clone(), ui, GROUP_HEADER_SIZE)
                                .with_color(theme().text_muted)
                                .finish(),
                        )
                        .finish(),
                )
                .finish(),
            )
            .with_child(row::close_slot(
                TabAction::CloseGroup(group),
                close.clone(),
                hovered,
                close_named,
                unread.map(|unread| row::unread_badge(Some(unread), false, ui)),
            ))
            .finish(),
        )
        .with_horizontal_padding(GROUP_HORIZONTAL_PADDING)
        .with_vertical_padding(GROUP_HEADER_VERTICAL_PADDING)
        .finish()
    })
    .on_click(move |_, ctx, _| {
        // The close button is a descendant, so a release over it hit-tests
        // true for both — the row's own guard, for the same reason.
        if guard.lock().is_hovered() {
            return;
        }
        ctx.dispatch_typed_action(WorkspaceAction::Tab(TabAction::ToggleGroup(group)));
    })
    .finish()
}

/// Every row the panel draws, gathered under the tab that owns it.
///
/// Built from [`TabStrip::rows`](crate::tab::TabStrip::rows) rather than by
/// walking the tabs again, because that function *is* the granularity rule —
/// a second walk here would be a second copy of it, free to disagree. The
/// filter is applied to what it yields, so a query narrows the rows the
/// granularity chose rather than choosing rows of its own.
fn rows_by_tab(
    workspace: &Workspace,
    app: &AppContext,
    query: &Query,
    granularity: Granularity,
) -> Vec<(TabId, Vec<PaneId>)> {
    let mut grouped: Vec<(TabId, Vec<PaneId>)> = Vec::new();

    for (tab, pane) in workspace.tabs().rows(granularity) {
        // The one thing the search does, and the only place it does it: a row
        // the query does not answer for is not built, so nothing downstream —
        // the chrome, the group header, the geometry a scroll reads — has to
        // know that a filter exists.
        //
        // Less the row a tab's menu is open on, which stays whatever the query
        // says. The menu is drawn by that row and by nothing else, and the
        // query is fixed while the menu holds the keyboard, but what it
        // matches is not: a status word, a title, a directory or a branch can
        // move on its own. A row that went out of the list under its menu took
        // the menu off screen and left it up, holding the keyboard — and any
        // rename being typed into it — with nothing drawn to say so. The row
        // goes when the menu does.
        if workspace.tab_context_menu().pane != Some(pane)
            && !search::keeps(workspace, app, query, granularity, tab, pane)
        {
            continue;
        }
        match grouped.last_mut() {
            // `rows` walks the tabs in order, so a tab's rows are always
            // contiguous and this never has to search backwards.
            Some((last, panes)) if *last == tab => panes.push(pane),
            _ => grouped.push((tab, vec![pane])),
        }
    }

    grouped
}

/// Whether the list builds a row for `pane`, asked with the list's own rules
/// rather than a copy of them: the rows the search left, from
/// [`rows_by_tab`] — which always leaves the one a tab's menu is open on —
/// less the members of a folded group, which [`group_block`] draws a heading
/// for and nothing under.
///
/// Whether the list is on screen at all is the caller's to ask. See
/// [`Workspace::panel_draws_row`].
pub(super) fn builds_row(workspace: &Workspace, app: &AppContext, pane: PaneId) -> bool {
    let granularity = workspace.options().granularity;
    let query = workspace.panel_search().query();
    rows_by_tab(workspace, app, &query, granularity)
        .into_iter()
        .any(|(tab, panes)| panes.contains(&pane) && !folded_away(workspace, tab))
}

/// Whether a tab is a member of a group that is folded.
fn folded_away(workspace: &Workspace, tab: TabId) -> bool {
    workspace
        .tabs()
        .get(tab)
        .and_then(Tab::group)
        .and_then(|group| workspace.tabs().group(group))
        .is_some_and(crate::tab::TabGroup::is_collapsed)
}

/// One tab in `Panes` granularity: a container around all of its rows.
///
/// Warp's `uses_outer_group_container == true` branch. No border on any edge:
/// the list has no gaps in it at all and a tab reads as a block rather than as
/// a card, with the fill an active or hovered tab takes doing the separating.
fn panes_tab(
    workspace: &Workspace,
    tab: TabId,
    panes: &[PaneId],
    in_group: bool,
    app: &AppContext,
) -> Box<dyn Element> {
    let Some(chrome) = workspace.tab_chrome(tab) else {
        log::error!("tab {tab:?} has no interaction state and was skipped");
        return Empty::new().finish();
    };
    let Some(tab_data) = workspace.tabs().get(tab) else {
        log::error!("tab {tab:?} came from `rows` and is not in the strip");
        return Empty::new().finish();
    };

    let is_active = workspace.tabs().is_active(tab);
    let header = shows_group_header(tab_data).then(|| tab_data.name().to_owned());
    let ui = workspace.fonts().ui;

    let mut rows = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch)
        .with_spacing(GROUP_ITEM_SPACING);
    for pane in panes {
        rows.add_child(
            geometry::Tracked::new(
                *pane,
                workspace.panel_rows(),
                row::render(workspace, tab, *pane, app),
            )
            .finish(),
        );
    }

    let body = Container::new(rows.finish())
        .with_padding(Padding {
            // Only when there is no header: the header's own bottom padding
            // has already separated it from the first row.
            top: if header.is_some() {
                0.
            } else {
                GROUP_HORIZONTAL_PADDING
            },
            left: GROUP_HORIZONTAL_PADDING,
            bottom: GROUP_BODY_BOTTOM_PADDING,
            right: GROUP_HORIZONTAL_PADDING,
        })
        .finish();

    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);
    if let Some(name) = header {
        column.add_child(group_header(name, tab, chrome.header.clone(), ui));
    }
    column.add_child(body);
    let column = column.finish();

    // A member of a group wears none of this: the group's own container is
    // already the box around it, and a second lift inside the first reads as
    // two nested cards. Warp's `uses_outer_group_container = !in_tab_group &&
    // …` is the same line.
    if in_group {
        return column;
    }

    Hoverable::new(chrome.container.clone(), move |mouse| {
        Container::new(column)
            .with_background_color(if is_active || mouse.is_hovered() {
                theme().overlay_1
            } else {
                Color::TRANSPARENT
            })
            .finish()
    })
    // No click handler on purpose, and Warp's container has none either — it
    // takes right-clicks, middle-clicks and drags. One here would fire in
    // *addition* to the row's, because a `Hoverable` hands an event to its
    // child and then still claims it. Selecting the tab from its chrome is
    // [`group_header`]'s job.
    .finish()
}

/// One tab in `Tabs` granularity: a bare container around its single row.
///
/// Warp's `uses_outer_group_container == false` branch. No header, no inset,
/// no borders — the tab's visual footprint is the row's footprint, and the
/// gaps between tabs come from the list column's spacing instead.
fn tabs_tab(
    workspace: &Workspace,
    tab: TabId,
    panes: &[PaneId],
    app: &AppContext,
) -> Box<dyn Element> {
    let Some(chrome) = workspace.tab_chrome(tab) else {
        log::error!("tab {tab:?} has no interaction state and was skipped");
        return Empty::new().finish();
    };

    let is_active = workspace.tabs().is_active(tab);
    let mut rows = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);
    // Always exactly one, because `rows` returns one pane per tab in this
    // granularity — the focused one, or the first visible one when the focused
    // pane has gone. The other panes are simply not listed: no count, no
    // expander, and the row silently re-targets as focus moves inside the tab.
    for pane in panes {
        rows.add_child(
            geometry::Tracked::new(
                *pane,
                workspace.panel_rows(),
                row::render(workspace, tab, *pane, app),
            )
            .finish(),
        );
    }
    let rows = rows.finish();

    Hoverable::new(chrome.container.clone(), move |mouse| {
        Container::new(rows)
            .with_background_color(if is_active || mouse.is_hovered() {
                theme().overlay_1
            } else {
                Color::TRANSPARENT
            })
            .finish()
    })
    .finish()
}

/// Whether a `Panes` tab names itself above its rows.
///
/// Warp's `should_show_tab_group_header(has_custom_title, is_being_renamed,
/// visible_pane_count) = has_custom_title || is_being_renamed ||
/// visible_pane_count > 1`. The first two clauses are permanently false in
/// Crook, which has no rename flow, so what is left is the third — the clause
/// Warp added to fix issue #9098, and the reason a single-pane tab shows no
/// redundant heading above its one row.
fn shows_group_header(tab: &Tab) -> bool {
    tab.panes().len() > 1
}

/// A `Panes` tab's name, above its rows.
///
/// Clicking it selects the tab, which is Warp's `render_group_header` →
/// `WorkspaceAction::ActivateTab`. It is the one part of a tab's chrome that
/// does something: the container around the rows takes right-clicks and
/// middle-clicks in Warp and no left-click at all, so the 8px inset and the
/// gaps between rows are inert there too, and a click handler on the container
/// here would fire *in addition to* the row's own — [`Hoverable`] hands an
/// event to its child and then still claims it — and re-target the tab on
/// every click meant for a row.
fn group_header(
    name: String,
    tab: TabId,
    state: MouseStateHandle,
    ui: FamilyId,
) -> Box<dyn Element> {
    Hoverable::new(state, move |mouse| {
        Container::new(
            Text::new(name, ui, GROUP_HEADER_SIZE)
                .with_color(if mouse.is_hovered() {
                    theme().text_primary
                } else {
                    theme().text_muted
                })
                .finish(),
        )
        .with_horizontal_padding(GROUP_HORIZONTAL_PADDING)
        .with_vertical_padding(GROUP_HEADER_VERTICAL_PADDING)
        .finish()
    })
    .on_click(move |_, ctx, _| {
        ctx.dispatch_typed_action(WorkspaceAction::Tab(TabAction::Select(tab)));
    })
    .finish()
}

/// What the panel says when there is nothing in it.
fn empty_state(ui: FamilyId, query: &Query) -> Box<dyn Element> {
    let line = if query.is_empty() {
        "No tabs open"
    } else {
        // The settings page's wording, for the box that behaves like the
        // settings page's box. A person who has emptied both lists in one
        // session should not have to read two sentences to learn the same
        // thing.
        "No tabs match your search."
    };

    Container::new(
        Text::new(line, ui, crate::style::text::BODY)
            .with_color(theme().text_muted)
            .finish(),
    )
    .with_uniform_padding(EMPTY_STATE_PADDING)
    .finish()
}

#[cfg(test)]
mod tests {
    use super::{Block, Count, TabId, associate, heading_line};

    #[test]
    fn the_count_is_the_group_s_and_says_what_a_search_left_of_it() {
        assert_eq!(Count { shown: 1, all: 1 }.label(), "1 tab");
        assert_eq!(Count { shown: 2, all: 2 }.label(), "2 tabs");
        // Under a search that hid one: the × beside this closes two.
        assert_eq!(Count { shown: 1, all: 2 }.label(), "1 of 2 tabs");
        assert_eq!(Count { shown: 0, all: 3 }.label(), "0 of 3 tabs");
    }

    #[test]
    fn a_heading_says_the_branch_its_checkouts_were_cut_from() {
        let whole = Count { shown: 2, all: 2 };

        assert_eq!(heading_line(Some("main"), whole), "main");
        // Before git has answered, and after the checkout it was cut from has
        // been closed: what the heading always said.
        assert_eq!(heading_line(None, whole), "2 tabs");
    }

    #[test]
    fn a_search_that_hid_a_row_takes_the_branch_back() {
        // The × beside the line closes both tabs, and with one of them hidden
        // the count is the half that cannot be seen — which outranks a branch
        // every row under it is already printing.
        assert_eq!(
            heading_line(Some("main"), Count { shown: 1, all: 2 }),
            "1 of 2 tabs"
        );
    }

    #[test]
    fn associate_reunites_each_block_with_its_row_in_strip_order() {
        let (a, b, c) = (TabId::next(), TabId::next(), TabId::next());

        // What the strip emits for three ungrouped tabs: one block each, in
        // strip order.
        let blocks = vec![
            Block {
                group: None,
                tabs: vec![a],
            },
            Block {
                group: None,
                tabs: vec![b],
            },
            Block {
                group: None,
                tabs: vec![c],
            },
        ];
        // A search that kept `a` and `c` and hid `b`. Panes are beside the
        // point here, so each row carries none.
        let rows = vec![(a, Vec::new()), (c, Vec::new())];

        let panel = associate(blocks, rows);

        let seen: Vec<TabId> = panel
            .iter()
            .map(|block| {
                assert_eq!(block.tabs.len(), 1, "an ungrouped block has one tab");
                block.tabs[0].0
            })
            .collect();
        assert_eq!(
            seen,
            vec![a, c],
            "the kept tabs come back in strip order and the hidden one's block is gone"
        );
    }
}
