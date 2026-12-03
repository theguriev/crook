//! The tab options menu: Warp's "View options" popup, geometry for geometry.
//!
//! Five sections in Warp's order — View as, Density, Pane title as, the
//! Show/Additional-metadata pair, and Show details on hover — inside a 200px
//! column. Every number in here is Warp's
//! (`app/src/workspace/view/vertical_tabs.rs:5733`), because the menu is
//! Warp's; the two places Crook deliberately differs are marked where they
//! happen. One row is Crook's own and sits with the last section: "Show tab
//! numbers", which is the only way to see which tab `cmd-4` means once the
//! tabs are named, and which Warp's rows have no key for.
//!
//! One menu, and it knows nothing about where it opens. Warp hangs it off a
//! gear and has two copies of this function for the two layouts that gear can
//! be in, which have drifted; Crook has no gear at all — the menu is about the
//! list, so the list's own secondary press opens it, and the corner it hangs
//! from is [`controls::options_ground`](super::controls)'s to choose.
//!
//! # Three rules the popup only half-works without
//!
//! **The root is a [`Container`] with a background.** A container is the only
//! element that records a hit rect, so a menu built out of flexes and texts
//! floats visually while every click passes through it to the tabs underneath.
//! That recorded rect is also what stops a click on the popup's own padding
//! from dismissing it: the popup paints one layer above the [`Dismiss`]
//! underlay, so a press anywhere over it is *covered* and never reaches the
//! dismiss branch. Warp needs an explicit `EventHandler` returning
//! `StopPropagation` for the same effect.
//!
//! **Clicking an option does not close the menu.** Each row is a [`Hoverable`]
//! with a click handler, and a `Hoverable` claims the press — so `Dismiss` sees
//! the event handled and returns before dismissing. The menu is a persistent
//! preferences panel: change the title field, turn two chips off, and only then
//! click away.
//!
//! **Pressing the ground again closes it once.** The ground is under the modal
//! underlay, so its own handler never fires; the press goes through the dismiss
//! path instead, which takes the secondary button as well as the primary one
//! for exactly this gesture. Letting the ground fire while the popup is open
//! would toggle twice in one press and leave the menu looking frozen open.
//!
//! Escape does not close it. Warp has no keydown handler anywhere in this path,
//! and this is a port of Warp's semantics rather than an improvement on them —
//! so the omission is deliberate and is written down here rather than left to
//! be read as an oversight.

use crookui_core::elements::{MouseStateHandle, Padding, Paragraph, Scrollable, WINDOW_INSET};
use crookui_core::fonts::FamilyId;
use crookui_core::prelude::*;

use crate::settings::{Density, Granularity, PrimaryInfo, resolve_subtitle, subtitle_options_for};
use crate::theme::theme;

use super::action::{OptionsAction, WorkspaceAction};
use super::tooltip::{Named, TipKey};
use super::view::Workspace;
use super::window_room::WindowRoom;

/// The popup's fixed width. Not derived from anything: Warp's panel is 248 and
/// its popup is 200, and the two numbers are unrelated.
const POPUP_WIDTH: f32 = 200.;

/// The corner radius of the popup shell and of a segmented control's track.
const POPUP_RADIUS: f32 = crate::style::radius::MEDIUM;

/// The least the popup is shortened to for a window shorter than it: a few
/// rows' worth, under which a menu that scrolls is a menu nobody can read.
const POPUP_LEAST_HEIGHT: f32 = 120.;

/// Every row, header and control is inset by this much. Dividers are not — they
/// are full-bleed, and getting that backwards is the most visible way to miss
/// the design.
const ROW_INSET: f32 = 16.;

/// The size of a check slot, and of a density icon.
const ICON_SIZE: f32 = 16.;

/// The check inside that slot, which is smaller than the slot the way every
/// icon here is smaller than the box it sits in.
const CHECK_SIZE: f32 = 13.;

/// Every label in the menu, the two "View as" segments among them.
///
/// The segments used to be set at 14, the one size in the popup that nothing
/// else in Crook used. A segment is a choice between two words in a row of
/// choices, which is what every other label here is too, and the extra two
/// points made "Tabs" and "Panes" read as headings over the rest of the menu
/// rather than as two of its options.
const LABEL_SIZE: f32 = crate::style::text::BODY;

/// What the "PR link" toggle admits when hovered.
///
/// Warp's info affordance says the GitHub CLI has to be installed and
/// authenticated, because Warp asks it for every row. Crook asks nothing to
/// find a link — the agent that opened the pull request says which — and a
/// person looking at a toggle for a chip no row shows yet wants to know
/// where one would come from.
pub(super) const PR_LINK_NOTE: &str =
    "Shown when the agent in a pane says which pull request it opened.";

/// The note's width, fixed rather than sized to its sentence.
///
/// Two things make "sized to content" wrong here and neither is obvious. A
/// [`Paragraph`] measured with no width to wrap to is one line however long,
/// and [`Stack`] lays an anchored child out against the *window* rather than
/// against the box it hangs off, so nothing anywhere in the path stops that
/// line from measuring four hundred pixels. A note twice the width of the menu
/// it belongs to hangs over the tabs on both sides of it.
pub(super) const NOTE_WIDTH: f32 = 176.;

/// The info dot's diameter, which the note is centred against.
pub(super) const INFO_DOT_SIZE: f32 = 12.;

/// Its stroke, in Lucide's 24-unit grid. See [`info_icon`].
const INFO_STROKE_WIDTH: f32 = 3.;

/// The whole popup.
pub(super) fn render(workspace: &Workspace) -> Box<dyn Element> {
    let options = workspace.options();
    let menu = workspace.menu();
    let ui = workspace.fonts().ui;

    // The info dot is drawn in exactly one state of the menu, and a dot that
    // is not drawn cannot receive the hover-out that would clear its mouse
    // state. Left alone, clicking the dot — which the row underneath claims,
    // turning "PR link" off and taking the dot away — leaves it believing it
    // is hovered, so switching "PR link" back on pops the note open with the
    // pointer nowhere near it. `tab_bar`'s close button closes the same trap
    // the same way.
    if options.density != Density::Expanded || !options.show_pr_link {
        menu.pr_link_info.lock().reset_interaction_state();
    }

    let mut column = Flex::column()
        .with_main_axis_size(MainAxisSize::Min)
        .with_cross_axis_alignment(CrossAxisAlignment::Stretch);

    column.add_child(header("View as", ui));
    column.add_child(segmented_track(
        text_segment(
            "Panes",
            options.granularity == Granularity::Panes,
            menu.panes.clone(),
            OptionsAction::SetGranularity(Granularity::Panes),
            ui,
        ),
        text_segment(
            "Tabs",
            options.granularity == Granularity::Tabs,
            menu.tabs.clone(),
            OptionsAction::SetGranularity(Granularity::Tabs),
            ui,
        ),
    ));

    column.add_child(divider());
    column.add_child(header("Density", ui));
    column.add_child(segmented_track(
        icon_segment(
            density_icon(Lucide::Menu),
            options.density == Density::Compact,
            menu.compact.clone(),
            OptionsAction::SetDensity(Density::Compact),
            workspace.named(COMPACT_TIP, "Compact", None),
        ),
        icon_segment(
            density_icon(Lucide::LayoutGrid),
            options.density == Density::Expanded,
            menu.expanded.clone(),
            OptionsAction::SetDensity(Density::Expanded),
            workspace.named(EXPANDED_TIP, "Expanded", None),
        ),
    ));

    column.add_child(divider());
    column.add_child(header("Pane title as", ui));
    for (primary, state) in [
        (PrimaryInfo::Command, &menu.primary_command),
        (PrimaryInfo::WorkingDirectory, &menu.primary_directory),
        (PrimaryInfo::Branch, &menu.primary_branch),
    ] {
        column.add_child(check_row(
            primary.label(),
            options.primary_info == primary,
            state.clone(),
            OptionsAction::SetPrimaryInfo(primary),
            None,
            ui,
        ));
    }

    column.add_child(divider());
    // The two arms of one conditional, which is why no state of the menu shows
    // both. Compact has no metadata line to hang a chip on, so its toggles
    // would be inert; Expanded's second line is chosen for it by the title
    // field, so it has no subtitle to offer.
    match options.density {
        Density::Compact => {
            column.add_child(header("Additional metadata", ui));
            let chosen = resolve_subtitle(options.primary_info, options.subtitle);
            let states = [&menu.subtitle_first, &menu.subtitle_second];
            for (subtitle, state) in subtitle_options_for(options.primary_info)
                .into_iter()
                .zip(states)
            {
                column.add_child(check_row(
                    subtitle.label(),
                    // Against the *resolved* subtitle, so the check is never
                    // beside an option the row is silently overriding.
                    chosen == subtitle,
                    state.clone(),
                    OptionsAction::SetSubtitle(subtitle),
                    None,
                    ui,
                ));
            }
        }
        Density::Expanded => {
            column.add_child(header("Show", ui));
            column.add_child(check_row(
                "PR link",
                options.show_pr_link,
                menu.pr_link.clone(),
                OptionsAction::ToggleShowPrLink,
                options
                    .show_pr_link
                    .then(|| InfoNote::new(menu.pr_link_info.clone(), PR_LINK_NOTE)),
                ui,
            ));
            column.add_child(check_row(
                "Diff stats",
                options.show_diff_stats,
                menu.diff_stats.clone(),
                OptionsAction::ToggleShowDiffStats,
                None,
                ui,
            ));
        }
    }

    column.add_child(divider());
    // The rows with no header above them, and the only options every state of
    // the menu shows. The number goes on a row's title line in both
    // densities, which is why it is not under Expanded's "Show".
    column.add_child(check_row(
        "Show details on hover",
        options.show_details_on_hover,
        menu.details_on_hover.clone(),
        OptionsAction::ToggleShowDetailsOnHover,
        None,
        ui,
    ));
    column.add_child(check_row(
        "Show tab numbers",
        options.show_tab_numbers,
        menu.tab_numbers.clone(),
        OptionsAction::ToggleShowTabNumbers,
        None,
        ui,
    ));
    column.add_child(check_row(
        "Sort by recent activity",
        options.sort_by_activity,
        menu.sort_by_activity.clone(),
        OptionsAction::ToggleSortByActivity,
        None,
        ui,
    ));

    // Warp opens its settings from the application menu bar and from
    // `cmd-,`; this popup has no such row. Crook has no menu bar at all, so
    // the one menu it does have carries the entry — otherwise the settings
    // page would be reachable only by a keystroke nobody was told about. It
    // opens a tab, so it is a `TabAction`, and the workspace takes the menu
    // down as it applies it.
    column.add_child(divider());
    column.add_child(settings_row(
        workspace
            .host()
            .sidebar_section_id(crate::plugins::settings::SETTINGS_SECTION),
        menu.settings.clone(),
        ui,
    ));

    let popup = ConstrainedBox::new(
        // Warp finishes this with `DropShadow::default()`. Crook's fragment
        // shader has no shadow branch — it was deliberately removed — so the
        // popup is separated from the strip by its border and by an opaque
        // ground instead. Rendering a shadow into nothing would be worse.
        //
        // The rows scroll, for the window shorter than the popup: the anchor
        // slides a popup on screen but cannot make it fit, and the rows past
        // the bottom edge were rows nobody could reach. `WindowRoom` is what
        // hands the popup the window's height to fit into; in a window with
        // room for it the scroll never moves and the picture is the same.
        Container::new(
            Scrollable::new(menu.scroll.clone(), column.finish())
                .with_scrollbar(theme().overlay_3)
                .finish(),
        )
        .with_vertical_padding(8.)
        .with_background_color(theme().surface_raised)
        .with_border(Border::all(1.).with_border_color(theme().overlay_1))
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(POPUP_RADIUS)))
        .finish(),
    )
    .with_width(POPUP_WIDTH)
    .finish();

    WindowRoom::new(popup)
        .with_height_inset(WINDOW_INSET, POPUP_LEAST_HEIGHT)
        .finish()
}

/// The row that opens the settings page.
///
/// Built here rather than through [`check_row`] because it is not a check row:
/// nothing about it is ever ticked, and passing `false` forever to a parameter
/// named `is_checked` would be a worse lie than eleven lines of layout. It
/// keeps that function's geometry — the same 16px slot, the same 8px gap — so
/// its label starts where every other label in the popup starts.
fn settings_row(
    settings: Option<crate::plugin::SectionId>,
    state: MouseStateHandle,
    ui: FamilyId,
) -> Box<dyn Element> {
    Hoverable::new(state, move |mouse| {
        let background = if mouse.is_hovered() {
            theme().overlay_1
        } else {
            Color::TRANSPARENT
        };

        Container::new(
            Flex::row()
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                .with_child(
                    Container::new(
                        ConstrainedBox::new(Empty::new().finish())
                            .with_width(ICON_SIZE)
                            .with_height(ICON_SIZE)
                            .finish(),
                    )
                    .with_margin_right(8.)
                    .finish(),
                )
                .with_child(
                    Text::new("Settings\u{2026}", ui, LABEL_SIZE)
                        .with_color(theme().text_primary)
                        .finish(),
                )
                .finish(),
        )
        .with_horizontal_padding(ROW_INSET)
        .with_vertical_padding(4.)
        .with_background_color(background)
        .finish()
    })
    .on_click(move |_, ctx, _| {
        ctx.dispatch_typed_action(WorkspaceAction::ShowSection(settings));
    })
    .finish()
}

/// A section heading: 12px sub-text, inset, with four pixels under it.
fn header(label: &'static str, ui: FamilyId) -> Box<dyn Element> {
    Container::new(
        Text::new(label, ui, LABEL_SIZE)
            .with_color(theme().text_muted)
            .finish(),
    )
    .with_horizontal_padding(ROW_INSET)
    .with_margin_bottom(4.)
    .finish()
}

/// A hairline between sections.
///
/// Full-bleed on purpose: it has no horizontal padding while every header and
/// row is inset 16, and that contrast is what makes the sections read as
/// sections.
fn divider() -> Box<dyn Element> {
    Container::new(
        ConstrainedBox::new(
            Container::new(Empty::new().finish())
                .with_background_color(theme().overlay_2)
                .finish(),
        )
        .with_height(1.)
        .finish(),
    )
    .with_margin_top(8.)
    .with_margin_bottom(8.)
    .finish()
}

/// The track two segments sit in: a rounded well, inset like a row.
fn segmented_track(left: Box<dyn Element>, right: Box<dyn Element>) -> Box<dyn Element> {
    Container::new(
        Container::new(
            Flex::row()
                .with_main_axis_size(MainAxisSize::Max)
                .with_cross_axis_alignment(CrossAxisAlignment::Center)
                // Each segment is exactly half the track, whatever is in it.
                .with_child(Expanded::new(1., left).finish())
                .with_child(Expanded::new(1., right).finish())
                .finish(),
        )
        .with_uniform_padding(4.)
        .with_background_color(theme().overlay_2)
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(POPUP_RADIUS)))
        .finish(),
    )
    .with_horizontal_padding(ROW_INSET)
    .with_padding_bottom(4.)
    .finish()
}

/// The fill behind a segment. Shared by both kinds, and the only thing the
/// icon segments change when they are selected.
fn segment_background(is_selected: bool, is_hovered: bool) -> Color {
    if is_selected {
        theme().overlay_3
    } else if is_hovered {
        theme().overlay_1
    } else {
        Color::TRANSPARENT
    }
}

/// Wraps a segment's content in its pill.
fn segment_pill(
    content: Box<dyn Element>,
    is_selected: bool,
    is_hovered: bool,
) -> Box<dyn Element> {
    Container::new(Align::new(content).finish())
        .with_background_color(segment_background(is_selected, is_hovered))
        .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
            crate::style::radius::SMALL,
        )))
        .with_vertical_padding(2.)
        .finish()
}

/// One half of the "View as" control.
///
/// The label *does* change colour with selection here. The icon segments below
/// deliberately do not — see [`icon_segment`].
fn text_segment(
    label: &'static str,
    is_selected: bool,
    state: MouseStateHandle,
    action: OptionsAction,
    ui: FamilyId,
) -> Box<dyn Element> {
    Hoverable::new(state, move |mouse| {
        segment_pill(
            Text::new(label, ui, LABEL_SIZE)
                .with_color(if is_selected {
                    theme().text_primary
                } else {
                    theme().text_muted
                })
                .finish(),
            is_selected,
            mouse.is_hovered(),
        )
    })
    .on_click(move |_, ctx, _| ctx.dispatch_typed_action(WorkspaceAction::Options(action)))
    .finish()
}

/// One half of the "Density" control.
///
/// The glyph is tinted `text_muted` whether or not this segment is selected —
/// only the pill behind it changes. That is not an oversight ported by
/// accident: Warp passes one `icon_color` into `render_popup_segment` and never
/// branches on selection, and the two adjacent controls having deliberately
/// different rules is visible in the design.
///
/// The "View as" segments say what they are in words; these are a picture of
/// three rules and one of four squares, so each names itself in a card.
fn icon_segment(
    glyph: Box<dyn Element>,
    is_selected: bool,
    state: MouseStateHandle,
    action: OptionsAction,
    named: Named,
) -> Box<dyn Element> {
    let segment = Hoverable::new(state, move |mouse| {
        segment_pill(
            ConstrainedBox::new(glyph)
                .with_width(ICON_SIZE)
                .with_height(ICON_SIZE)
                .finish(),
            is_selected,
            mouse.is_hovered(),
        )
    })
    .on_click(move |_, ctx, _| ctx.dispatch_typed_action(WorkspaceAction::Options(action)))
    .finish();
    named.wrap(segment).finish()
}

/// What names the Compact segment, and what `--tooltip` calls it.
const COMPACT_TIP: TipKey = TipKey::new("density-compact");

/// The Expanded segment's.
const EXPANDED_TIP: TipKey = TipKey::new("density-expanded");

/// The Compact mark, and the Expanded one.
///
/// Warp draws `WarpIcon::Menu01` — three rules — beside four squares, which is
/// `menu` and `layout-grid` in Lucide almost exactly. Both used to be built
/// out of `Container`s here, seven of them between the two, because there was
/// nothing else to build them out of.
fn density_icon(icon: Lucide) -> Box<dyn Element> {
    Icon::new(icon, ICON_SIZE)
        .with_color(theme().text_muted)
        .finish()
}

/// An affordance that explains, on hover, where an option's data comes from.
///
/// Warp's `ShowToggleInfoTooltip`, which it hangs off "PR link" when GitHub CLI
/// validation is suppressed. Crook's answer does not depend on configuration —
/// the link is the agent's to give — so the note is always attached while the
/// toggle is on.
struct InfoNote {
    state: MouseStateHandle,
    text: &'static str,
}

impl InfoNote {
    fn new(state: MouseStateHandle, text: &'static str) -> Self {
        Self { state, text }
    }
}

/// One exclusive or toggled option: a 16x16 check slot, a gap, a label.
///
/// The slot is 16x16 whether or not it holds a check, so a label never shifts
/// when the selection moves — and the label is `text_primary` selected *or*
/// not. Dimming the unselected rows is the obvious instinct and it is not what
/// Warp does; the check glyph is the only difference.
///
/// One renderer for all four of Warp's check lists. Warp has four copies of it
/// because each closes over a different settings enum; an [`OptionsAction`]
/// built by the caller removes the reason.
fn check_row(
    label: &'static str,
    is_checked: bool,
    state: MouseStateHandle,
    action: OptionsAction,
    info: Option<InfoNote>,
    ui: FamilyId,
) -> Box<dyn Element> {
    Hoverable::new(state, move |mouse| {
        let check: Box<dyn Element> = if is_checked {
            Align::new(
                Icon::new(Lucide::Check, CHECK_SIZE)
                    .with_color(theme().text_primary)
                    .finish(),
            )
            .finish()
        } else {
            Empty::new().finish()
        };

        let mut row = Flex::row().with_cross_axis_alignment(CrossAxisAlignment::Center);
        row.add_child(
            Container::new(
                ConstrainedBox::new(check)
                    .with_width(ICON_SIZE)
                    .with_height(ICON_SIZE)
                    .finish(),
            )
            .with_margin_right(8.)
            .finish(),
        );
        row.add_child(
            Text::new(label, ui, LABEL_SIZE)
                .with_color(theme().text_primary)
                .finish(),
        );
        if let Some(info) = info {
            row.add_child(
                Container::new(info_icon(&info, ui))
                    .with_padding_left(4.)
                    .finish(),
            );
        }

        Container::new(row.finish())
            .with_horizontal_padding(ROW_INSET)
            .with_vertical_padding(2.)
            // Full-bleed across the whole 198px content width, square-cornered,
            // because the background covers the inset padding and the column
            // stretches its children.
            .with_background_color(if mouse.is_hovered() {
                theme().overlay_1
            } else {
                Color::TRANSPARENT
            })
            .finish()
    })
    .on_click(move |_, ctx, _| ctx.dispatch_typed_action(WorkspaceAction::Options(action)))
    .finish()
}

/// The 12x12 info dot, and the note it shows while the pointer is on it.
///
/// The note is an anchored overlay child of a [`Stack`] around the dot, so it
/// escapes the menu's own column without changing its layout. It is added last,
/// which is the rule every anchored child obeys: an element hit-tests against
/// the topmost overlay that existed when it painted.
fn info_icon(info: &InfoNote, ui: FamilyId) -> Box<dyn Element> {
    let text = info.text;
    Hoverable::new(info.state.clone(), move |mouse| {
        // Lucide's `info` is an outlined circle with an `i` in it, which is
        // this dot's whole content — so the dot is the icon now, rather than a
        // filled circle with a letter of the interface font on top of it. The
        // stroke is heavier than Lucide's default because at twelve pixels its
        // default is two thirds of one, and a ring that thin disappears
        // against a raised surface.
        let dot = Icon::new(Lucide::Info, INFO_DOT_SIZE)
            .with_stroke_width(INFO_STROKE_WIDTH)
            .with_color(theme().text_muted)
            .finish();

        if !mouse.is_hovered() {
            return dot;
        }

        let mut stack = Stack::new().with_child(dot);
        stack.add_anchored_overlay_child(
            note_panel(text, ui),
            AnchorTo {
                // Above the dot and centred on it, which is Warp's
                // `ParentAnchor::TopMiddle` → `ChildAnchor::BottomMiddle` with
                // its -4 offset. [`Corner`] has only the four corners, so the
                // centring is the offset's job — exact, because the note's
                // width is a constant rather than whatever the sentence
                // happens to measure.
                //
                // Above rather than below, and that is not a matter of taste.
                // An overlay covers only what was painted *before* it, so a
                // note hung below the dot floats over the "Diff stats" row
                // while that row goes on hit-testing as uncovered — the exact
                // inversion of the rule the whole layer scheme rests on. Hung
                // above, it covers rows the popup painted earlier, and they
                // report themselves covered.
                parent: Corner::TopLeft,
                child: Corner::BottomLeft,
                offset: vec2f(-(NOTE_WIDTH - INFO_DOT_SIZE) / 2., -4.),
                keep_on_screen: true,
                keep_clear_of_parent: false,
                flip_to_fit: false,
            },
        );
        stack.finish()
    })
    .finish()
}

/// The floating panel the note is written in: a fixed-width paragraph.
///
/// Wrapped by measure at [`NOTE_WIDTH`], which is what makes the panel's width
/// the one number here: the lines were once counted in characters and
/// clipped as a belt to those braces, since a face wider than the count
/// assumed would have painted past the border.
fn note_panel(text: &str, ui: FamilyId) -> Box<dyn Element> {
    let paragraph = Paragraph::new(text.to_owned(), ui, crate::style::text::CAPTION)
        .with_color(theme().text_primary)
        .finish();

    ConstrainedBox::new(
        Container::new(paragraph)
            .with_background_color(theme().surface_raised)
            .with_border(Border::all(1.).with_border_color(theme().overlay_2))
            .with_corner_radius(CornerRadius::with_all(Radius::Pixels(
                crate::style::radius::SMALL,
            )))
            .with_padding(Padding {
                top: 4.,
                left: 8.,
                bottom: 5.,
                right: 8.,
            })
            .finish(),
    )
    .with_width(NOTE_WIDTH)
    .finish()
}
