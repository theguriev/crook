//! What comes back, and what a file nobody meant cannot do.
//!
//! Every case here runs with no window, no GPU and no shell: a session is a
//! shape, and restoring one is arithmetic over a strip.

use super::*;
use crate::tab::{Direction, TabAction, TabEffect};

/// A strip of one tab, split `panes` ways to the right.
fn split(panes: usize) -> TabStrip {
    let mut strip = TabStrip::new();
    for _ in 1..panes {
        strip.apply(TabAction::Split(Direction::Right));
    }
    strip
}

/// The titles of every pane of every tab, in bar order.
fn titles(strip: &TabStrip) -> Vec<Vec<String>> {
    strip
        .iter()
        .map(|tab| {
            tab.panes()
                .iter()
                .map(|pane| pane.title().to_owned())
                .collect()
        })
        .collect()
}

/// A scratch directory nothing else is using.
fn scratch(name: &str) -> PathBuf {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = std::env::temp_dir().join(format!(
        "crook-session-{name}-{}-{serial}",
        std::process::id()
    ));
    let _ = fs::create_dir_all(&directory);
    directory
}

#[test]
fn test_a_window_of_tabs_and_splits_comes_back_the_shape_it_was() {
    let mut strip = split(3);
    strip.apply(TabAction::New);
    strip.apply(TabAction::Split(Direction::Down));
    let before = titles(&strip);

    let restored = Session::of(&strip, None)
        .restore()
        .expect("there was something to restore");

    assert_eq!(titles(&restored), before);
    assert_eq!(restored.len(), 2);
    assert_eq!(
        restored.iter().next().expect("a first tab").panes().len(),
        3
    );
}

#[test]
fn test_a_rename_comes_back_and_the_name_it_replaced_comes_back_with_it() {
    // Both halves, because they are kept in two different places: a tab's name
    // is the snapshot's own field and a pane's is one beside the title it
    // overrides. The name a tab was *born* with is neither — it is rebuilt on
    // the way in, and without it a tab that came back renamed would have
    // nowhere to go when the rename was taken back.
    let mut strip = split(1);
    let tab = strip.iter().next().expect("a first tab").id();
    let pane = strip
        .iter()
        .next()
        .expect("a first tab")
        .panes()
        .focused_id();
    let born_as = strip.get(tab).expect("the tab is open").name().to_owned();

    strip
        .get_mut(tab)
        .expect("the tab is open")
        .set_name(Some("release work".to_owned()));
    strip
        .pane_mut(pane)
        .expect("the pane is open")
        .session_mut()
        .custom_title = Some("the long build".to_owned());

    let mut restored = Session::of(&strip, None)
        .restore()
        .expect("there was something to restore");
    let back = restored.iter().next().expect("a first tab").id();

    assert_eq!(restored.get(back).expect("the tab").name(), "release work");
    assert_eq!(
        restored
            .get(back)
            .expect("the tab")
            .panes()
            .focused()
            .expect("a focused pane")
            .title(),
        "the long build"
    );

    restored.get_mut(back).expect("the tab").set_name(None);
    assert_eq!(
        restored.get(back).expect("the tab").name(),
        born_as,
        "a rename taken back after a restart had nowhere to go"
    );
}

#[test]
fn test_every_identity_is_minted_fresh() {
    // A restored window has to be indistinguishable from one somebody opened
    // by hand. An id from a previous process means nothing in this one, and
    // one that collided with a live id would make every lookup resolve to the
    // wrong pane.
    let strip = split(2);
    let old: Vec<_> = strip.panes().map(|(_, pane)| pane.id()).collect();

    let restored = Session::of(&strip, None).restore().expect("restored");
    let new: Vec<_> = restored.panes().map(|(_, pane)| pane.id()).collect();

    assert_eq!(old.len(), new.len());
    for id in &new {
        assert!(!old.contains(id), "{id:?} came from the previous process");
    }
}

#[test]
fn test_the_active_tab_and_the_focused_pane_come_back() {
    let mut strip = split(3);
    strip.apply(TabAction::New);
    strip.apply(TabAction::New);

    // The middle tab, and its first pane rather than the one a split focused.
    let middle = strip.iter().nth(1).expect("three tabs").id();
    strip.apply(TabAction::Select(middle));
    let first_of_the_first = strip
        .iter()
        .next()
        .expect("a first tab")
        .panes()
        .iter()
        .next()
        .expect("a first pane")
        .id();
    strip.apply(TabAction::FocusPane(first_of_the_first));

    // Focusing a pane activates its tab, so put the middle one back.
    let middle = strip.iter().nth(1).expect("three tabs").id();
    strip.apply(TabAction::Select(middle));

    let restored = Session::of(&strip, None).restore().expect("restored");

    assert_eq!(
        restored.index_of(restored.active_id()),
        Some(1),
        "the second tab was the active one"
    );
    let first = restored.iter().next().expect("a first tab");
    assert_eq!(
        first.panes().index_of(first.panes().focused_id()),
        Some(0),
        "the first pane of the first tab had the keyboard"
    );
}

#[test]
fn test_a_dragged_divider_survives() {
    let mut strip = split(2);
    let panes: Vec<_> = strip.panes().map(|(_, pane)| pane.id()).collect();
    strip.apply(TabAction::ResizePanes {
        before: panes[0],
        after: panes[1],
        leading: 0.75,
    });

    let restored = Session::of(&strip, None).restore().expect("restored");
    let flexes: Vec<_> = restored.panes().map(|(_, pane)| pane.flex()).collect();

    assert!((flexes[0] - 1.5).abs() < 1e-5, "{flexes:?}");
    assert!((flexes[1] - 0.5).abs() < 1e-5);
}

#[test]
fn test_a_zoom_survives_and_the_split_under_it_does_too() {
    let mut strip = split(3);
    let panes: Vec<_> = strip.panes().map(|(_, pane)| pane.id()).collect();
    strip.apply(TabAction::FocusPane(panes[1]));
    strip.apply(TabAction::ZoomPane);

    let restored = Session::of(&strip, None).restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert!(group.is_zoomed());
    assert_eq!(group.len(), 3, "the hidden panes came back with the zoom");
    assert_eq!(
        group.index_of(group.focused_id()),
        Some(1),
        "the zoomed pane is the one that was zoomed"
    );
}

#[test]
fn test_a_file_that_zooms_a_tab_of_one_pane_restores_a_tab_that_is_not() {
    // A tab of one pane cannot be zoomed by hand, and a file that says one
    // was is a file this build did not write.
    let snapshot = TabSnapshot {
        zoomed: true,
        panes: vec![PaneSnapshot::default()],
        ..TabSnapshot::default()
    };
    let session = Session {
        tabs: vec![snapshot],
        ..Session::default()
    };

    let restored = session.restore().expect("restored");
    assert!(!restored.active().expect("a tab").panes().is_zoomed());
}

#[test]
fn test_the_split_axis_survives() {
    // Both ways. The file stores the axis as one flag, and a split downwards
    // is what restoring it comes to when the flag is at its default — so a
    // snapshot that lost the axis altogether put every side-by-side split
    // back one above the other, and a test of the downward split alone
    // could not see it.
    for (direction, axis) in [
        (Direction::Down, SplitAxis::Vertical),
        (Direction::Right, SplitAxis::Horizontal),
    ] {
        let mut strip = TabStrip::new();
        strip.apply(TabAction::Split(direction));
        assert_eq!(
            strip.active().expect("a tab").panes().root_axis(),
            Some(axis)
        );

        let restored = Session::of(&strip, None).restore().expect("restored");
        assert_eq!(
            restored.active().expect("a tab").panes().root_axis(),
            Some(axis),
            "a split {direction:?} came back on the other axis"
        );
    }
}

/// A 2×2 with both kinds of divider dragged, and its panes as `[top left,
/// top right, bottom left, bottom right]`.
fn grid() -> (TabStrip, [crate::tab::PaneId; 4]) {
    let mut strip = TabStrip::new();
    let focused = |strip: &TabStrip| strip.active().expect("a tab").panes().focused_id();
    let a = focused(&strip);
    strip.apply(TabAction::Split(Direction::Right));
    let b = focused(&strip);
    strip.apply(TabAction::Split(Direction::Down));
    let d = focused(&strip);
    strip.apply(TabAction::FocusPane(a));
    strip.apply(TabAction::Split(Direction::Down));
    let c = focused(&strip);
    strip.apply(TabAction::ResizePanes {
        before: a,
        after: b,
        leading: 0.3,
    });
    strip.apply(TabAction::ResizePanes {
        before: b,
        after: d,
        leading: 0.8,
    });
    (strip, [a, b, c, d])
}

/// A tab's split with every pane named by its place in render order, so two
/// processes' trees can be compared.
fn split_shape(group: &PaneGroup) -> String {
    let mut shape = format!("{:?}", group.layout());
    for (position, pane) in group.iter().enumerate() {
        shape = shape.replace(&format!("{:?})", pane.id()), &format!("#{position})"));
    }
    shape
}

#[test]
fn test_a_nested_split_comes_back_as_it_was() {
    let (mut strip, [_, _, _, d]) = grid();
    strip.apply(TabAction::FocusPane(d));
    strip.apply(TabAction::ZoomPane);
    let was = strip.active().expect("a tab").panes();

    let restored = Session::of(&strip, None).restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert_eq!(split_shape(group), split_shape(was));
    assert!(
        split_shape(group).contains("Vertical"),
        "{}",
        split_shape(group)
    );
    let shares = |group: &PaneGroup| group.iter().map(Pane::flex).collect::<Vec<_>>();
    assert_eq!(shares(group), shares(was));
    assert_eq!(group.index_of(group.focused_id()), Some(3));
    assert!(group.is_zoomed());
}

#[test]
fn test_a_nested_split_is_still_a_row_to_a_build_from_before() {
    // An older build ignores `layout`, and reads `horizontal` and `panes` the
    // way it always did: the four panes in one row, rather than a dropped tab.
    let (strip, _) = grid();
    let json = serde_json::to_value(Session::of(&strip, None)).expect("serialisable");
    let tab = &json["tabs"][0];

    assert_eq!(tab["horizontal"], true, "the outermost split is a row");
    assert_eq!(tab["panes"].as_array().map(Vec::len), Some(4));
    assert_eq!(
        tab["layout"][0]["split"]["children"], 2,
        "the row, then the cells under it: {tab}"
    );
}

#[test]
fn test_a_file_from_before_splits_could_nest_restores_as_it_always_did() {
    // A column of three with a dragged divider and the middle pane focused,
    // written with no `layout` at all.
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work", "horizontal": false, "focused": 1, "zoomed": false,
            "panes": [{"title": "one", "flex": 1.5}, {"title": "two", "flex": 0.5},
                      {"title": "three", "flex": 1.0}]}]}"#,
    )
    .expect("an old file reads");
    assert_eq!(session.tabs[0].layout, None);

    let restored = session.restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert_eq!(
        split_shape(group),
        "Split { axis: Vertical, flex: 1.0, children: [Pane(#0), Pane(#1), Pane(#2)] }"
    );
    let shares: Vec<f32> = group.iter().map(Pane::flex).collect();
    assert_eq!(shares, [1.5, 0.5, 1.0]);
    let titles: Vec<&str> = group.iter().map(Pane::title).collect();
    assert_eq!(titles, ["one", "two", "three"]);
    let ids: Vec<_> = group.iter().map(Pane::id).collect();
    assert_eq!(group.focused_id(), ids[1]);
    assert_eq!(
        group.mru(),
        [ids[1], ids[2], ids[0]],
        "the order of use a restore always left: the focused pane, then the \
         rest last to first"
    );
}

#[test]
fn test_a_lone_panes_share_comes_back_as_it_was_written() {
    // Meaningless on screen, and still what the file said: a restore that
    // rewrote it would write a different file back over an untouched window.
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work", "panes": [{"title": "one", "flex": 0.5}]}]}"#,
    )
    .expect("reads");

    let restored = session.restore().expect("restored");

    assert_eq!(Session::of(&restored, None).tabs[0].panes[0].flex, 0.5);
}

#[test]
fn test_shares_a_fold_made_small_come_back_as_they_were() {
    // A row of a pane and a column, the row's divider dragged almost to the
    // end, the column's lower pane split into a row and the upper one
    // closed: the row folds into the outer one, and its two panes share
    // the column's sliver between them — well under the floor a drag stops
    // at. A restore that took them for a file's garbage gave each a whole
    // share, and the window came back with the big pane a third of the row.
    let mut strip = TabStrip::new();
    let focused = |strip: &TabStrip| strip.active().expect("a tab").panes().focused_id();
    let a = focused(&strip);
    strip.apply(TabAction::Split(Direction::Right));
    let b = focused(&strip);
    strip.apply(TabAction::Split(Direction::Down));
    strip.apply(TabAction::ResizePanes {
        before: a,
        after: b,
        leading: 0.99,
    });
    strip.apply(TabAction::Split(Direction::Right));
    strip.apply(TabAction::ClosePane(b));
    let shares = |strip: &TabStrip| {
        strip
            .panes()
            .map(|(_, pane)| pane.flex())
            .collect::<Vec<_>>()
    };
    let live = shares(&strip);
    assert!(
        live[1] < 0.08,
        "the fold left the shares it should: {live:?}"
    );

    let restored = Session::of(&strip, None).restore().expect("restored");

    assert_eq!(shares(&restored), live);
}

#[test]
fn test_shares_no_layout_could_add_up_are_brought_back_into_range() {
    // Two shares near `f32::MAX` add up to infinity, and every pane of the
    // branch then divides by it.
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work",
            "panes": [{"title": "one", "flex": 3e38}, {"title": "two", "flex": 3e38},
                      {"title": "three", "flex": 1.0}],
            "layout": [{"split": {"horizontal": true, "children": 2}},
                {"pane": 0},
                {"split": {"horizontal": false, "flex": 3e38, "children": 2}},
                {"pane": 1}, {"pane": 2}]}]}"#,
    )
    .expect("reads");

    let restored = session.restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    let total: f32 =
        group.iter().map(Pane::flex).sum::<f32>() + group.root_flexes().iter().sum::<f32>();
    assert!(total.is_finite(), "{total}");
}

#[test]
fn test_the_focused_pane_is_the_one_the_file_names_whatever_order_the_layout_puts_it_in() {
    // `focused` is a position in `panes`. A layout that draws them in
    // another order — a hand edit — must not move the keyboard to whichever
    // pane is drawn at that position.
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work", "focused": 0,
            "panes": [{"title": "one"}, {"title": "two"}],
            "layout": [{"split": {"horizontal": true, "children": 2}}, {"pane": 1}, {"pane": 0}]}]}"#,
    )
    .expect("reads");

    let restored = session.restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert_eq!(group.focused().map(Pane::title), Some("one"));
}

#[test]
fn test_a_split_nested_as_deep_as_a_person_can_split_still_reads_back() {
    // Splitting the newest pane down, then right, then down, nests one branch
    // inside the last each time. Written as nested JSON, three levels a
    // branch, forty-odd of them passed the parser's depth limit, and the
    // whole file — every tab in it — failed to read.
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);
    for turn in 0..60 {
        let direction = if turn % 2 == 0 {
            Direction::Down
        } else {
            Direction::Right
        };
        strip.apply(TabAction::Split(direction));
    }
    let text = serde_json::to_string(&Session::of(&strip, None)).expect("serialisable");

    let read: Session = serde_json::from_str(&text).expect("the file reads back");

    assert_eq!(read.tabs.len(), 2, "a tab was lost");
    assert!(read.tabs[1].layout.is_some(), "the shape was lost");
}

#[test]
fn test_a_layout_of_endless_one_child_branches_is_cut_short() {
    // A file nobody wrote: a branch inside a branch a hundred thousand times.
    // Rebuilt as written, that is a hundred thousand frames of recursion.
    let mut cells = String::new();
    for _ in 0..100_000 {
        cells.push_str(r#"{"split": {"horizontal": true, "children": 1}},"#);
    }
    cells.push_str(r#"{"pane": 0}"#);
    let text = format!(
        r#"{{"tabs": [{{"name": "work", "panes": [{{"title": "one"}}, {{"title": "two"}}],
            "layout": [{cells}]}}]}}"#
    );
    let session: Session = serde_json::from_str(&text).expect("reads");

    let restored = session.restore().expect("restored");

    assert_eq!(restored.active().expect("a tab").panes().len(), 2);
}

#[test]
fn test_a_layout_that_does_not_name_every_pane_once_is_mended() {
    // A hand edit: the first pane twice, a pane that is not there, a branch
    // with nothing in it and the third pane not at all. Every pane still
    // comes back, once, in a tree in shape.
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work", "panes": [{"title": "one"}, {"title": "two"}, {"title": "three"}],
            "layout": [{"split": {"horizontal": false, "flex": 1.0, "children": 5}},
                {"pane": 0}, {"pane": 0}, {"pane": 7},
                {"split": {"horizontal": true, "children": 0}},
                {"split": {"horizontal": true, "children": 1}},
                {"pane": 1}]}]}"#,
    )
    .expect("reads");

    let restored = session.restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert_eq!(
        split_shape(group),
        "Split { axis: Horizontal, flex: 1.0, children: [Split { axis: Vertical, flex: 1.0, \
         children: [Pane(#0), Pane(#1)] }, Pane(#2)] }"
    );
}

#[test]
fn test_a_layout_this_build_cannot_read_costs_the_shape_and_not_the_tab() {
    let session: Session = serde_json::from_str(
        r#"{"tabs": [{"name": "work", "horizontal": true,
            "panes": [{"title": "one"}, {"title": "two"}], "layout": "a circle"}]}"#,
    )
    .expect("the rest of the tab still reads");

    let restored = session.restore().expect("restored");
    let group = restored.active().expect("a tab").panes();

    assert_eq!(
        split_shape(group),
        "Split { axis: Horizontal, flex: 1.0, children: [Pane(#0), Pane(#1)] }"
    );
}

#[test]
fn test_a_working_directory_that_is_gone_is_not_restored() {
    // A repository moved or deleted between two launches. Starting a shell in
    // a directory that is not there is answered by most shells with `/`, which
    // is a worse answer than the directory Crook was started from.
    let strip = TabStrip::new();
    let mut session = Session::of(&strip, None);
    session.tabs[0].panes[0].working_directory = Some(PathBuf::from("/nowhere/at/all"));

    let restored = session.restore().expect("restored");
    let directory = restored
        .panes()
        .next()
        .map(|(_, pane)| pane.session())
        .and_then(|session| session.working_directory.clone());

    assert_ne!(directory.as_deref(), Some(Path::new("/nowhere/at/all")));
}

#[test]
fn test_a_directory_that_is_still_there_is_restored() {
    let directory = scratch("directory");
    let strip = TabStrip::new();
    let mut session = Session::of(&strip, None);
    session.tabs[0].panes[0].working_directory = Some(directory.clone());

    let restored = session.restore().expect("restored");
    let restored_directory = restored
        .panes()
        .next()
        .map(|(_, pane)| pane.session())
        .and_then(|session| session.working_directory.clone());

    assert_eq!(restored_directory.as_deref(), Some(directory.as_path()));
}

#[test]
fn test_a_file_that_describes_nothing_opens_a_fresh_window() {
    assert!(Session::default().is_empty());
    assert!(Session::default().restore().is_none());

    // A tab with no panes is not a tab. It cannot be represented by the strip
    // and must not become one.
    let session = Session {
        tabs: vec![TabSnapshot::default()],
        ..Session::default()
    };
    assert!(session.is_empty());
    assert!(session.restore().is_none());
}

#[test]
fn test_a_file_nobody_meant_cannot_open_ten_thousand_ptys() {
    let session = Session {
        tabs: (0..MAX_TABS * 4)
            .map(|_| TabSnapshot {
                name: "agent".to_owned(),
                panes: (0..MAX_PANES * 4)
                    .map(|_| PaneSnapshot {
                        title: "agent".to_owned(),
                        ..PaneSnapshot::default()
                    })
                    .collect(),
                ..TabSnapshot::default()
            })
            .collect(),
        ..Session::default()
    };

    let restored = session.restore().expect("restored");
    assert_eq!(restored.len(), MAX_TABS);
    for (_, _) in restored.panes() {}
    assert_eq!(
        restored.active().expect("a tab").panes().len(),
        MAX_PANES,
        "a tab took more panes than the bound allows"
    );
}

#[test]
fn test_an_active_index_past_the_end_selects_the_last_tab_rather_than_nothing() {
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);
    let mut session = Session::of(&strip, None);
    session.active = 99;

    let restored = session.restore().expect("restored");
    assert_eq!(restored.index_of(restored.active_id()), Some(1));
}

#[test]
fn test_a_flex_a_layout_could_not_use_falls_back_to_an_even_share() {
    // The number comes out of a file. A zero, a negative or a `NaN` is a pane
    // a flex layout gives no space to — a pane nobody can see or get back.
    for written in [0., -1., f32::NAN, f32::INFINITY] {
        let strip = TabStrip::new();
        let mut session = Session::of(&strip, None);
        session.tabs[0].panes[0].flex = written;

        let restored = session.restore().expect("restored");
        let flex = restored
            .panes()
            .next()
            .map(|(_, pane)| pane.flex())
            .expect("a pane");
        assert!(
            flex.is_finite() && flex > 0.,
            "a stored {written} resolved to {flex}"
        );
    }
}

#[test]
fn test_a_session_survives_the_round_trip_through_a_file() {
    let directory = scratch("round-trip");
    let path = directory.join("session.json");

    let mut strip = split(2);
    strip.apply(TabAction::New);
    let session = Session::of(&strip, Some(Placement::sized([1280., 800.])));
    session.save_blocking(&path).expect("writable");

    let reread = Session::load(&path);
    assert_eq!(reread, session);
    assert_eq!(reread.window_size(), Some([1280., 800.]));
    assert_eq!(titles(&reread.restore().expect("restored")), titles(&strip));
}

#[test]
fn test_a_file_that_cannot_be_read_is_a_fresh_window_and_a_line_in_the_log() {
    let directory = scratch("unreadable");

    // Missing: the ordinary first run.
    assert!(Session::load(directory.join("nothing.json")).is_empty());

    // Present and not JSON at all.
    let path = directory.join("broken.json");
    fs::write(&path, "{ not json").expect("writable");
    assert!(Session::load(&path).is_empty());

    // JSON, and not the shape this build expects.
    fs::write(&path, "[1, 2, 3]").expect("writable");
    assert!(Session::load(&path).is_empty());

    // JSON of the right shape with a key this build has never heard of, which
    // is what a *newer* Crook's file looks like.
    fs::write(&path, r#"{"tabs": [], "tomorrows_key": 7}"#).expect("writable");
    assert!(Session::load(&path).is_empty());
}

#[test]
fn test_a_tab_this_build_cannot_read_costs_that_tab_and_not_the_window() {
    // One tab whose `panes` is not a list — a value from another build, or a
    // hand edit — used to refuse the whole file, and the window opened with
    // nothing in it: the one outcome the file exists to prevent. The other
    // tab comes back, and so does everything beside the key that did not
    // read.
    let directory = scratch("one-bad-tab");
    let path = directory.join("session.json");
    fs::write(
        &path,
        r#"{
          "tabs": [
            {"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]},
            {"name": "broken", "panes": "not a list"}
          ],
          "active": 1,
          "window": "wide",
          "groups": [{"name": "work", "collapsed": true}]
        }"#,
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        session
            .tabs
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["kept"],
        "the tab that read is not there, or the one that did not is"
    );
    assert_eq!(session.active, 1, "a key that read on its own was lost");
    assert_eq!(
        session.window, None,
        "the key that could not be read takes its default"
    );
    assert_eq!(session.groups.len(), 1, "the groups beside it were lost");
    assert!(!session.is_empty());
}

#[test]
fn test_a_dropped_tab_before_the_active_one_keeps_the_active_one_selected() {
    // `active` is a position in the file's tab list, so a tab dropped *before*
    // it slides every later tab — the active one among them — down a place.
    // Read whole from the file, the index would then point one tab too far.
    // Here the first tab is unreadable and the *second* was active, so the
    // survivors are [b, c] and the active one is `b`, now at position 0.
    let directory = scratch("early-bad-tab");
    let path = directory.join("session.json");
    fs::write(
        &path,
        r#"{
          "tabs": [
            {"name": "a", "panes": "not a list"},
            {"name": "b", "panes": [{"title": "b", "flex": 1.0}]},
            {"name": "c", "panes": [{"title": "c", "flex": 1.0}]}
          ],
          "active": 1
        }"#,
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        session
            .tabs
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["b", "c"],
        "the unreadable first tab is dropped and the rest kept in order"
    );
    assert_eq!(
        session.active, 0,
        "the active tab `b` moved from position 1 to 0 when `a` was dropped"
    );

    let restored = session.restore().expect("two tabs restored");
    assert_eq!(
        restored.index_of(restored.active_id()),
        Some(0),
        "the tab the file marked active comes back selected, not the one after it"
    );
}

/// The backups under `directory`, in name order — oldest first.
fn backups(directory: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(directory.join(BACKUP_DIRECTORY))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    found.sort();
    found
}

#[test]
fn test_a_file_that_did_not_read_whole_is_kept_as_it_was_before_the_salvage() {
    // The salvage drops the tab it cannot read and the next save writes a
    // file that parses over it — so the copy is the only place the dropped
    // tab can still be seen, and it has to be the bytes as they were, not a
    // re-serialisation of what survived.
    let directory = scratch("backup");
    let path = directory.join("session.json");
    let broken = r#"{"tabs": [{"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]}, {"name": "broken", "panes": "not a list"}], "active": 0}"#;
    fs::write(&path, broken).expect("writable");

    let session = Session::load(&path);
    assert_eq!(session.tabs.len(), 1, "the salvage itself still happened");

    let kept = backups(&directory);
    assert_eq!(kept.len(), 1, "one copy, and only one: {kept:?}");
    let name = kept[0]
        .file_name()
        .and_then(|name| name.to_str())
        .expect("a name");
    assert!(
        name.starts_with("session-") && name.ends_with(".json"),
        "named as a dated session file, not {name}"
    );
    assert_eq!(
        fs::read(&kept[0]).expect("readable"),
        broken.as_bytes(),
        "the copy is the file as it was"
    );
}

#[test]
fn test_a_file_that_is_not_utf8_is_kept_and_its_other_tabs_come_back() {
    // One byte that is not UTF-8, in one tab's name. The read used to fail
    // outright and take the first-run path: nothing logged, nothing kept, and
    // the next save wrote an empty window over both tabs.
    let directory = scratch("not-utf8");
    let path = directory.join("session.json");
    let mut bytes = br#"{"tabs": [{"name": "caf"#.to_vec();
    bytes.push(0xE9);
    bytes.extend_from_slice(
        br#"", "panes": [{"title": "x", "flex": 1.0}]}, {"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]}], "active": 1}"#,
    );
    fs::write(&path, &bytes).expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        session.tabs.len(),
        2,
        "both tabs read, the bad byte replaced"
    );
    assert_eq!(session.active, 1);

    let kept = backups(&directory);
    assert_eq!(kept.len(), 1, "one copy, and only one: {kept:?}");
    assert_eq!(
        fs::read(&kept[0]).expect("readable"),
        bytes,
        "the copy is the file as it was"
    );
}

#[test]
fn test_a_fourth_backup_removes_the_oldest() {
    let directory = scratch("backup-prune");
    let path = directory.join("session.json");
    let older = directory.join(BACKUP_DIRECTORY);
    fs::create_dir_all(&older).expect("writable");
    // Dated before any clock this test can run under, so the copy made now
    // is the newest of the four by name, which is how the pruning orders
    // them.
    for stamp in ["20200101-000000", "20200101-000001", "20200101-000002"] {
        fs::write(older.join(format!("session-{stamp}.json")), "{}").expect("writable");
    }
    fs::write(&path, "{ not json").expect("writable");

    Session::load(&path);

    let kept = backups(&directory);
    assert_eq!(kept.len(), BACKUPS_KEPT, "three kept, not {kept:?}");
    assert!(
        !older.join("session-20200101-000000.json").exists(),
        "the oldest copy is the one that goes"
    );
    assert!(
        older.join("session-20200101-000002.json").exists(),
        "a newer copy than the oldest is kept"
    );
}

#[test]
fn test_a_file_that_reads_whole_makes_no_backup_and_no_directory() {
    let directory = scratch("no-backup");
    let path = directory.join("session.json");
    Session::of(&split(2), None)
        .save_blocking(&path)
        .expect("writable");

    assert!(!Session::load(&path).is_empty());

    assert!(
        !directory.join(BACKUP_DIRECTORY).exists(),
        "a file that read has nothing to keep a copy of"
    );
}

#[test]
fn test_a_backup_directory_that_cannot_be_made_still_salvages() {
    // A file where the folder should be is the shape of a thing a person
    // did by hand, and it must cost the copy and nothing else: the tabs that
    // read still come back.
    let directory = scratch("backup-blocked");
    let path = directory.join("session.json");
    fs::write(directory.join(BACKUP_DIRECTORY), "in the way").expect("writable");
    fs::write(
        &path,
        r#"{"tabs": [{"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]}, {"name": "broken", "panes": "not a list"}]}"#,
    )
    .expect("writable");

    let session = Session::load(&path);

    assert_eq!(
        session
            .tabs
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["kept"],
        "the salvage was lost with the copy"
    );
    assert!(
        directory.join(BACKUP_DIRECTORY).is_file(),
        "the thing in the way was not touched"
    );
}

#[test]
fn test_where_the_window_was_and_what_it_was_doing_survive_the_round_trip() {
    // A window maximised on a second monitor: the corner and the size are
    // the ones it goes back to, and the flag is what puts it back over them.
    let directory = scratch("placement");
    let path = directory.join("session.json");
    let placed = Placement {
        size: [1100., 700.],
        position: Some([2240, 120]),
        maximized: true,
        fullscreen: false,
    };
    let session = Session::of(&split(1), Some(placed));
    session.save_blocking(&path).expect("writable");

    let reread = Session::load(&path);
    assert_eq!(reread, session);
    assert_eq!(reread.window_size(), Some([1100., 700.]));
    assert_eq!(reread.window_position, Some([2240, 120]));
    assert!(reread.maximized && !reread.fullscreen);

    // And fullscreen, on a desktop that says nothing about where a window is.
    let fullscreen = Placement {
        position: None,
        maximized: false,
        fullscreen: true,
        ..placed
    };
    let session = Session::of(&split(1), Some(fullscreen));
    session.save_blocking(&path).expect("writable");
    let reread = Session::load(&path);
    assert_eq!(reread.window_position, None);
    assert!(reread.fullscreen && !reread.maximized);
}

#[test]
fn test_a_file_written_before_the_window_s_place_was_kept_still_restores() {
    // What every session file on disk looks like the day this build arrives:
    // a size, and nothing about where or how. It comes back with its tabs and
    // its size, and the desktop places an ordinary window.
    let directory = scratch("before-placement");
    let path = directory.join("session.json");
    fs::write(
        &path,
        r#"{
          "tabs": [{"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]}],
          "active": 0,
          "window": [1280.0, 800.0],
          "groups": []
        }"#,
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(session.window_size(), Some([1280., 800.]));
    assert_eq!(session.window_position, None);
    assert!(!session.maximized && !session.fullscreen);
    assert!(
        !directory.join(BACKUP_DIRECTORY).exists(),
        "a file this build reads whole was taken for one it could not"
    );
    assert_eq!(
        titles(&session.restore().expect("restored")),
        [["kept".to_owned()]]
    );
}

#[test]
fn test_a_window_place_that_does_not_read_costs_that_and_not_the_rest() {
    // A hand edit that wrote the corner as a string. The salvage reads the
    // keys one at a time, and the state and the tabs beside it still read.
    let directory = scratch("bad-placement");
    let path = directory.join("session.json");
    fs::write(
        &path,
        r#"{
          "tabs": [{"name": "kept", "panes": [{"title": "kept", "flex": 1.0}]}],
          "window": [1280.0, 800.0],
          "window_position": "top left",
          "maximized": true
        }"#,
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(session.window_position, None);
    assert!(session.maximized, "a key that read on its own was lost");
    assert_eq!(session.window_size(), Some([1280., 800.]));
    assert!(!session.is_empty());
}

#[test]
fn test_a_window_size_a_person_could_not_see_is_refused() {
    for size in [[0., 0.], [-100., 200.], [f32::NAN, 600.]] {
        let session = Session {
            window: Some(size),
            ..Session::default()
        };
        assert_eq!(session.window_size(), None, "{size:?}");
    }
}

/// The blocks a strip draws, as each group's name and its tabs' names.
fn shape(strip: &TabStrip) -> Vec<(Option<String>, Vec<String>)> {
    strip
        .blocks()
        .into_iter()
        .map(|block| {
            (
                block
                    .group
                    .and_then(|id| strip.group(id))
                    .map(|group| group.name().to_owned()),
                block
                    .tabs
                    .iter()
                    .filter_map(|id| strip.get(*id))
                    .map(|tab| tab.name().to_owned())
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn test_a_group_comes_back_with_its_name_its_members_and_its_fold() {
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);
    let first = strip.iter().next().expect("a first tab").id();
    strip.apply(TabAction::NewInGroupOf(first));
    let group = strip.get(first).and_then(Tab::group).expect("grouped");
    strip.rename_group(group, "crook");
    strip.apply(TabAction::ToggleGroup(group));
    let before = shape(&strip);

    let restored = Session::of(&strip, None)
        .restore()
        .expect("there was something to restore");

    assert_eq!(shape(&restored), before);
    assert_eq!(
        restored.groups().count(),
        1,
        "the group came back once, or not at all"
    );
    assert!(
        restored.groups().next().expect("a group").is_collapsed(),
        "a group folded away came back open"
    );
}

#[test]
fn test_a_file_that_scattered_a_group_gathers_it_again() {
    // A session file is a file a person can edit, and members that are not
    // contiguous are a strip the panel cannot draw. Gathered at the first
    // member's place rather than refused: a window is better than no window.
    let session = Session {
        tabs: vec![
            TabSnapshot {
                name: "one".to_owned(),
                panes: vec![PaneSnapshot::default()],
                group: Some(0),
                ..TabSnapshot::default()
            },
            TabSnapshot {
                name: "two".to_owned(),
                panes: vec![PaneSnapshot::default()],
                group: None,
                ..TabSnapshot::default()
            },
            TabSnapshot {
                name: "three".to_owned(),
                panes: vec![PaneSnapshot::default()],
                group: Some(0),
                ..TabSnapshot::default()
            },
        ],
        groups: vec![GroupSnapshot {
            name: "scattered".to_owned(),
            collapsed: false,
        }],
        ..Session::default()
    };

    let restored = session.restore().expect("three tabs");

    assert_eq!(
        shape(&restored),
        vec![
            (
                Some("scattered".to_owned()),
                vec!["one".to_owned(), "three".to_owned()]
            ),
            (None, vec!["two".to_owned()]),
        ]
    );
}

#[test]
fn test_a_group_naming_no_tab_that_came_back_is_not_created() {
    let session = Session {
        tabs: vec![TabSnapshot {
            name: "alone".to_owned(),
            panes: vec![PaneSnapshot::default()],
            group: Some(9),
            ..TabSnapshot::default()
        }],
        groups: vec![GroupSnapshot {
            name: "empty".to_owned(),
            collapsed: false,
        }],
        ..Session::default()
    };

    let restored = session.restore().expect("one tab");

    assert_eq!(restored.groups().count(), 0);
    assert_eq!(shape(&restored), vec![(None, vec!["alone".to_owned()])]);
}

#[test]
fn test_a_chosen_emoji_comes_back_and_a_bad_one_reads_as_none() {
    let mut strip = split(1);
    strip.apply(TabAction::New);
    let ids: Vec<crate::tab::TabId> = strip.iter().map(crate::tab::Tab::id).collect();
    strip.apply(TabAction::SetEmoji {
        tab: ids[0],
        emoji: crate::tab::TabEmoji::new("\u{1f98a}"),
    });

    let mut session = Session::of(&strip, None);
    assert_eq!(session.tabs[0].emoji.as_deref(), Some("\u{1f98a}"));
    // A hand-edited file: more than one grapheme is the first of them, and
    // nothing but space is no emoji rather than a refusal.
    session.tabs[1].emoji = Some("   ".to_owned());

    let restored = session.restore().expect("there was something to restore");
    let emoji: Vec<Option<String>> = restored
        .iter()
        .map(|tab| tab.emoji().map(|emoji| emoji.as_str().to_owned()))
        .collect();
    assert_eq!(emoji, [Some("\u{1f98a}".to_owned()), None]);
}

#[test]
fn test_a_pin_and_a_colour_come_back() {
    // The order already comes back with the list; these two are what make a
    // pinned tab *stay* at the front of its block afterwards and what draws
    // the stripe on its rows. A colour is written by name rather than by an
    // enum's discriminant, so a file survives the enum being reordered.
    let mut strip = split(1);
    strip.apply(TabAction::New);
    let ids: Vec<crate::tab::TabId> = strip.iter().map(crate::tab::Tab::id).collect();

    strip.apply(TabAction::TogglePin(ids[1]));
    strip.apply(TabAction::SetColor {
        tab: ids[1],
        color: Some(crate::tab::TabColor::Magenta),
    });

    let restored = Session::of(&strip, None)
        .restore()
        .expect("there was something to restore");
    let pinned: Vec<bool> = restored.iter().map(crate::tab::Tab::is_pinned).collect();
    let colors: Vec<Option<crate::tab::TabColor>> =
        restored.iter().map(crate::tab::Tab::color).collect();

    assert_eq!(
        pinned,
        [true, false],
        "the pin did not come back where it was"
    );
    assert_eq!(
        colors,
        [Some(crate::tab::TabColor::Magenta), None],
        "the colour did not come back on the tab that had it"
    );
}

#[test]
fn a_pinned_tab_in_a_group_that_is_not_first_keeps_its_group_in_place() {
    // Every tab was adopted before any group existed, and each adoption
    // settled the pins across what looked like one ungrouped run: the pinned
    // tab went to the very front of the strip, its group was gathered there,
    // and the tab that was selected by position was a different tab.
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);
    let second = strip.iter().nth(1).expect("a second tab").id();
    strip.apply(TabAction::NewInGroupOf(second));
    let third = strip.active_id();
    strip.apply(TabAction::TogglePin(third));
    strip.apply(TabAction::New);
    let fourth = strip.active_id();
    strip.apply(TabAction::NewInGroupOf(fourth));
    strip.apply(TabAction::TogglePin(strip.active_id()));
    let first = strip.iter().next().expect("a first tab").id();
    strip.apply(TabAction::Select(first));
    let before = shape(&strip);
    assert_eq!(before.len(), 3, "one lone tab, then two groups: {before:?}");

    let restored = Session::of(&strip, None)
        .restore()
        .expect("there was something to restore");

    assert_eq!(shape(&restored), before, "the order did not come back");
    assert_eq!(
        restored.active().expect("a tab").name(),
        strip.active().expect("a tab").name(),
        "a different tab came back selected"
    );
}

#[test]
fn a_tab_dropped_ahead_of_the_selected_one_does_not_move_the_selection() {
    let session: Session = serde_json::from_str(
        r#"{
            "tabs": [
                {"name": "a", "panes": []},
                {"name": "b", "panes": [{"title": "b", "flex": 1.0}]},
                {"name": "c", "panes": [{"title": "c", "flex": 1.0}]}
            ],
            "active": 1
        }"#,
    )
    .expect("reads whole");

    let restored = session.restore().expect("two tabs");
    assert_eq!(restored.active().expect("a tab").name(), "b");

    // And an index past the end is the last tab, as it was.
    let past = Session {
        active: 9,
        ..session
    };
    assert_eq!(
        past.restore()
            .expect("two tabs")
            .active()
            .expect("a tab")
            .name(),
        "c"
    );
}

/// The order a strip's tabs were used in, as their places in the bar.
fn order_of_use(strip: &TabStrip) -> Vec<usize> {
    strip
        .mru()
        .iter()
        .map(|id| strip.index_of(*id).expect("the order names only open tabs"))
        .collect()
}

#[test]
fn the_order_the_tabs_were_used_in_comes_back() {
    // Used the fifth, the first, the third, then the second, so the tab used
    // before the second is the third — not the end of the bar, which is
    // where a restore that adds the tabs in bar order put it.
    let mut strip = TabStrip::new();
    for _ in 1..5 {
        strip.apply(TabAction::New);
    }
    let ids: Vec<TabId> = strip.iter().map(Tab::id).collect();
    for position in [4, 0, 2, 1] {
        strip.apply(TabAction::Select(ids[position]));
    }
    assert_eq!(order_of_use(&strip), [1, 2, 0, 4, 3]);

    let restored = Session::of(&strip, None).restore().expect("five tabs");

    assert_eq!(order_of_use(&restored), [1, 2, 0, 4, 3]);
    assert_eq!(
        restored.used_before().and_then(|id| restored.index_of(id)),
        Some(2),
        "back went to a tab nobody had come from"
    );
}

#[test]
fn a_file_without_the_order_of_use_still_puts_its_active_tab_first() {
    // Written before the order was kept, or edited by hand: a tab with no
    // place goes after every tab with one, and the active tab leads whatever
    // its number says, since the head of the order is the tab on screen.
    let session: Session = serde_json::from_str(
        r#"{
            "tabs": [
                {"name": "a", "panes": [{"title": "a", "flex": 1.0}]},
                {"name": "b", "panes": [{"title": "b", "flex": 1.0}], "recency": 0},
                {"name": "c", "panes": [{"title": "c", "flex": 1.0}]},
                {"name": "d", "panes": [{"title": "d", "flex": 1.0}], "recency": 1}
            ],
            "active": 2
        }"#,
    )
    .expect("reads whole");

    let restored = session.restore().expect("four tabs");

    assert_eq!(restored.active().expect("a tab").name(), "c");
    assert_eq!(order_of_use(&restored), [2, 1, 3, 0]);
}

#[test]
fn a_tab_opened_after_a_restore_is_named_past_every_pane_that_came_back() {
    // One tab split in two is `agent 1` and `agent 2`; the counter was moved
    // once for the one tab, and the next tab was `agent 2` again.
    let strip = split(2);
    let mut restored = Session::of(&strip, None).restore().expect("it restores");
    let back: Vec<String> = titles(&restored).into_iter().flatten().collect();
    assert_eq!(back, ["agent 1", "agent 2"], "the split did not come back");

    restored.apply(TabAction::New);
    let new = restored
        .active()
        .expect("a tab is active")
        .name()
        .to_owned();
    assert_eq!(new, "agent 3");
}

#[test]
fn a_tab_opened_after_a_restore_is_named_past_the_gap_a_closed_tab_left() {
    // `agent 2` closed before the restore: `agent 1` and `agent 3` come back,
    // and two of them counted to 2, which is the next name but one — and
    // the one after that was `agent 3` again.
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);
    strip.apply(TabAction::New);
    let second = strip.iter().nth(1).expect("a second tab").id();
    strip.apply(TabAction::Close(second));

    let mut restored = Session::of(&strip, None).restore().expect("it restores");
    let back: Vec<String> = restored.iter().map(|tab| tab.name().to_owned()).collect();
    assert_eq!(back, ["agent 1", "agent 3"], "the strip did not come back");

    restored.apply(TabAction::New);
    let new = restored
        .active()
        .expect("a tab is active")
        .name()
        .to_owned();
    assert_eq!(new, "agent 4");
}

/// A strip of one tab split once per pane given, each pane working in its
/// directory and running its command.
fn running(panes: &[(&Path, Option<&str>)]) -> TabStrip {
    let mut strip = split(panes.len());
    let ids: Vec<crate::tab::PaneId> = strip.panes().map(|(_, pane)| pane.id()).collect();
    for (id, (directory, command)) in ids.into_iter().zip(panes) {
        let session = strip.pane_mut(id).expect("the pane is open").session_mut();
        session.working_directory = Some(directory.to_path_buf());
        session.set_running_command(command.map(str::to_owned));
    }
    strip
}

/// The agent every pane of a strip names, in strip order.
fn agents(strip: &TabStrip) -> Vec<Option<String>> {
    strip
        .panes()
        .map(|(_, pane)| pane.session().agent().map(str::to_owned))
        .collect()
}

/// What each pane of a session's first tab says its agent was.
fn written_agents(session: &Session) -> Vec<Option<&str>> {
    session.tabs[0]
        .panes
        .iter()
        .map(|pane| pane.agent.as_deref())
        .collect()
}

/// The lines a restored strip offers, with the built-in spellings.
fn offers(strip: &TabStrip) -> Vec<(crate::tab::PaneId, String)> {
    resume_offers(strip, |program, resume| {
        crate::agent::resume_line(program, resume).map(str::to_owned)
    })
}

#[test]
fn a_pane_running_an_agent_is_remembered_by_the_agent_s_name() {
    let directory = scratch("agent-name");
    let strip = running(&[
        (&directory, Some("claude")),
        (&directory, Some("cargo test")),
        (&directory, None),
    ]);

    assert_eq!(
        written_agents(&Session::of(&strip, None)),
        [Some("claude"), None, None],
        "only the pane running an agent names one"
    );
}

#[test]
fn only_the_program_is_written_and_never_the_prompt_after_it() {
    // The rest of the command line is where a person types the prompt, and
    // the session file is a file anybody with the home directory can read.
    let directory = scratch("agent-prompt");
    let path = directory.join("session.json");
    let strip = running(&[
        (&directory, Some("claude \"fix the bug\"")),
        (
            &directory,
            Some("/usr/local/bin/codex --model o4 'port the tab bar'"),
        ),
    ]);
    Session::of(&strip, None)
        .save_blocking(&path)
        .expect("writable");

    let written = fs::read_to_string(&path).expect("readable");
    assert!(written.contains("\"agent\": \"claude\""), "{written}");
    assert!(written.contains("\"agent\": \"codex\""), "{written}");
    for kept_out in [
        "fix the bug",
        "port the tab bar",
        "--model",
        "/usr/local/bin",
    ] {
        assert!(
            !written.contains(kept_out),
            "the file holds {kept_out:?}: {written}"
        );
    }
}

#[test]
fn a_program_that_is_not_a_known_agent_is_not_remembered() {
    let directory = scratch("agent-unknown");
    let strip = running(&[
        (&directory, Some("vim claude.md")),
        (&directory, Some("claudette")),
        (&directory, Some("cargo test")),
    ]);

    assert_eq!(
        written_agents(&Session::of(&strip, None)),
        [None, None, None]
    );
}

#[test]
fn a_remembered_agent_survives_the_round_trip_and_is_still_remembered_before_it_runs() {
    let directory = scratch("agent-round-trip");
    let path = directory.join("session.json");
    let session = Session::of(&running(&[(&directory, Some("claude"))]), None);
    session.save_blocking(&path).expect("writable");

    let reread = Session::load(&path);
    assert_eq!(reread, session);
    assert_eq!(written_agents(&reread), [Some("claude")]);

    let restored = reread.restore().expect("restored");
    assert_eq!(agents(&restored), [Some("claude".to_owned())]);
    // The restored window saves the moment its shell reports a directory,
    // long before anybody has pressed Enter on the resume line; a file
    // written then that had forgotten the agent would come back from a
    // second restart with nothing to offer.
    assert_eq!(
        written_agents(&Session::of(&restored, None)),
        [Some("claude")]
    );
}

#[test]
fn a_file_from_before_agents_were_remembered_reads_whole() {
    let directory = scratch("agent-old-file");
    let path = directory.join("session.json");
    fs::write(
        &path,
        r#"{"tabs": [{"name": "old", "panes": [{"title": "old", "flex": 1.0}]}]}"#,
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(written_agents(&session), [None]);
    assert!(
        backups(&directory).is_empty(),
        "a file missing the new key was treated as one that did not read"
    );
}

#[test]
fn an_agent_that_is_not_a_name_costs_its_resume_line_and_not_its_tab() {
    let directory = scratch("agent-salvage");
    let path = directory.join("session.json");
    let elsewhere = scratch("agent-salvage-directory");
    fs::write(
        &path,
        serde_json::json!({
            "tabs": [
                {"name": "kept", "panes": [{"title": "kept", "flex": 1.0, "agent": 7}]},
                {"name": "also", "panes": [{"title": "also", "flex": 1.0, "agent": "claude",
                    "working_directory": elsewhere}]},
                {"name": "edited", "panes": [{"title": "edited", "flex": 1.0,
                    "agent": "rm -rf ~", "working_directory": elsewhere}]},
            ]
        })
        .to_string(),
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        session
            .tabs
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["kept", "also", "edited"],
        "a bad agent cost a tab"
    );
    assert_eq!(session.tabs[0].panes[0].agent, None);
    assert_eq!(session.tabs[1].panes[0].agent.as_deref(), Some("claude"));

    // A name no agent answers to is kept in the file as it was written and
    // restored as nothing: what is offered comes from the table, never from
    // the file.
    let restored = session.restore().expect("restored");
    assert_eq!(agents(&restored), [None, Some("claude".to_owned()), None]);
}

#[test]
fn an_agent_whose_directory_is_gone_comes_back_offering_nothing() {
    // Its conversation is keyed by that directory, and the shell comes back
    // somewhere else: a resume line there would resume some other
    // directory's conversation, or none.
    let directory = scratch("agent-gone");
    let mut session = Session::of(&running(&[(&directory, Some("claude"))]), None);
    session.tabs[0].panes[0].working_directory = Some(PathBuf::from("/nowhere/at/all"));

    let restored = session.restore().expect("restored");
    assert_eq!(agents(&restored), [None]);
    assert!(offers(&restored).is_empty());
}

#[test]
fn a_pane_on_another_machine_is_written_with_it_and_comes_back_as_a_shell_on_this_one() {
    // The far side of an ssh, in a directory this machine has too, running
    // an agent there. The file says where the shell was and on which
    // machine. What comes back is a new shell here, so neither the far
    // side's directory nor its agent is the pane's: the directory here is
    // this machine's checkout of something, and the conversation is on the
    // other machine with the shell that had it.
    let directory = scratch("remote-pane");
    let path = directory.join("session.json");
    let mut strip = running(&[(&directory, Some("claude"))]);
    let pane = strip.focused_pane_id().expect("a pane");
    strip
        .pane_mut(pane)
        .expect("the pane is open")
        .session_mut()
        .set_remote(crate::tab::Remote {
            host: "buildbox".to_owned(),
            directory: directory.clone(),
        });

    let session = Session::of(&strip, None);
    let written = &session.tabs[0].panes[0];
    assert_eq!(written.remote_host.as_deref(), Some("buildbox"));
    assert_eq!(
        written.working_directory.as_deref(),
        Some(directory.as_path())
    );
    session.save_blocking(&path).expect("writable");
    let reread = Session::load(&path);
    assert_eq!(reread, session);

    let restored = reread.restore().expect("restored");
    let came_back = restored
        .panes()
        .next()
        .map(|(_, pane)| pane.session())
        .expect("a pane came back");
    assert_ne!(
        came_back.working_directory.as_deref(),
        Some(directory.as_path()),
        "a shell here was started in the far side's directory"
    );
    assert_eq!(came_back.remote, None, "a shell here is on this machine");
    assert_eq!(agents(&restored), [None]);
    assert!(offers(&restored).is_empty());
}

#[test]
fn a_file_from_before_remote_hosts_were_written_comes_back_on_this_machine() {
    let directory = scratch("remote-old-file");
    let path = directory.join("session.json");
    fs::write(
        &path,
        serde_json::json!({
            "tabs": [{"name": "old", "panes": [{
                "title": "old",
                "working_directory": directory,
                "flex": 1.0,
            }]}],
        })
        .to_string(),
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(session.tabs[0].panes[0].remote_host, None);
    assert!(backups(&directory).is_empty());
    let restored = session.restore().expect("restored");
    let came_back = restored
        .panes()
        .next()
        .and_then(|(_, pane)| pane.session().working_directory.clone());
    assert_eq!(came_back.as_deref(), Some(directory.as_path()));
}

#[test]
fn a_restored_agent_is_forgotten_once_anything_runs_in_its_pane() {
    let directory = scratch("agent-forgotten");
    let session = Session::of(&running(&[(&directory, Some("claude"))]), None);

    // The resume line itself: the agent is still claude, now running.
    let mut restored = session.restore().expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let resumed = restored.pane_mut(pane).expect("the pane").session_mut();
    assert!(
        !resumed.set_running_command(Some("claude --continue".to_owned())),
        "resuming the agent is not a change of agent"
    );
    assert!(
        resumed.set_running_command(None),
        "the agent it resumed ending is"
    );
    assert_eq!(
        resumed.agent(),
        None,
        "the agent was quit, so nothing is offered"
    );

    // Something else instead: the offer is spent.
    let mut restored = session.restore().expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let other = restored.pane_mut(pane).expect("the pane").session_mut();
    assert!(other.set_running_command(Some("ls".to_owned())));
    assert_eq!(other.agent(), None);
    assert!(!other.set_running_command(None));

    // Something too quick to be seen running, seen only finishing: spent
    // all the same.
    let mut restored = session.restore().expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let quick = restored.pane_mut(pane).expect("the pane").session_mut();
    assert!(quick.command_finished(), "a finished `cd` changed nothing");
    assert_eq!(quick.agent(), None);

    // But a command finishing does not end an agent the pane is running
    // now: the mark can be an earlier command's, read in the same breath as
    // the agent starting.
    let mut restored = session.restore().expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let resumed = restored.pane_mut(pane).expect("the pane").session_mut();
    resumed.set_running_command(Some("claude --continue".to_owned()));
    assert!(!resumed.command_finished());
    assert_eq!(resumed.agent(), Some("claude"));
}

#[test]
fn a_restored_pane_is_offered_its_agent_s_resume_line() {
    let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(|name| scratch(&format!("offer-{name}")));
    let session = Session::of(
        &running(&[
            (&a, Some("claude")),
            (&b, Some("codex")),
            (&c, Some("gemini")),
            (&d, Some("opencode")),
            (&e, Some("cargo test")),
        ]),
        None,
    );

    let restored = session.restore().expect("restored");
    let panes: Vec<_> = restored.panes().map(|(_, pane)| pane.id()).collect();
    assert_eq!(
        offers(&restored),
        [
            (panes[0], "claude --continue".to_owned()),
            (panes[1], "codex resume --last".to_owned()),
            (panes[2], "gemini --resume latest".to_owned()),
        ],
        "each agent's own line, and nothing for one with no line or no agent"
    );
}

#[test]
fn two_panes_of_one_agent_in_one_directory_are_each_offered_the_picker() {
    // The directory is the key, and it names one conversation where the two
    // panes had two: the most recent would put the same one in both.
    let [shared, alone, gemini] =
        ["shared", "alone", "gemini"].map(|name| scratch(&format!("pick-{name}")));
    let session = Session::of(
        &running(&[
            (&shared, Some("claude")),
            (&shared, Some("claude --model opus")),
            (&alone, Some("claude")),
            (&shared, Some("codex")),
            (&gemini, Some("gemini")),
            (&gemini, Some("gemini")),
        ]),
        None,
    );

    let restored = session.restore().expect("restored");
    let panes: Vec<_> = restored.panes().map(|(_, pane)| pane.id()).collect();
    assert_eq!(
        offers(&restored),
        [
            (panes[0], "claude --resume".to_owned()),
            (panes[1], "claude --resume".to_owned()),
            (panes[2], "claude --continue".to_owned()),
            // Another agent in the same directory keeps its own key.
            (panes[3], "codex resume --last".to_owned()),
            // Gemini has no picker to offer, and its newest twice is worse
            // than nothing.
        ]
    );
}

/// What each pane of a session's first tab says its agent was started
/// through.
fn written_launchers(session: &Session) -> Vec<Option<&str>> {
    session.tabs[0]
        .panes
        .iter()
        .map(|pane| pane.launcher.as_deref())
        .collect()
}

#[test]
fn an_agent_started_through_a_launcher_is_remembered_with_it_and_nothing_else_of_the_line() {
    let directory = scratch("launcher-written");
    let path = directory.join("session.json");
    let strip = running(&[
        (
            &directory,
            Some("GEMINI_API_KEY=secret npx -y @google/gemini-cli -i 'port the tab bar'"),
        ),
        (
            &directory,
            Some("mise x --quiet -j 8 node@22 -- codex --model o4"),
        ),
        (&directory, Some("env ANTHROPIC_API_KEY=secret claude")),
        // A sandbox no resume line would keep: no agent, and no path.
        (
            &directory,
            Some("mise x --allow-read /srv/confined -- claude"),
        ),
        // Another directory's agents, however env or npm was told it.
        (&directory, Some("env -iC/srv/elsewhere claude")),
        (
            &directory,
            Some("npx --workspace=packages/web @openai/codex"),
        ),
    ]);
    Session::of(&strip, None)
        .save_blocking(&path)
        .expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        written_agents(&session),
        [
            Some("gemini"),
            Some("codex"),
            Some("claude"),
            None,
            None,
            None
        ]
    );
    assert_eq!(
        written_launchers(&session),
        [
            Some("npx @google/gemini-cli"),
            Some("mise x node@22 -- codex"),
            None,
            None,
            None,
            None
        ]
    );
    let written = fs::read_to_string(&path).expect("readable");
    for kept_out in [
        "secret",
        "API_KEY",
        "port the tab bar",
        "npx -y",
        "--quiet",
        "/srv/confined",
        "--allow-read",
        "/srv/elsewhere",
        "packages/web",
        "--model",
    ] {
        assert!(
            !written.contains(kept_out),
            "the file holds {kept_out:?}: {written}"
        );
    }
}

#[test]
fn a_restored_pane_is_offered_its_resume_line_through_the_launcher_it_ran() {
    let [gemini, codex, claude, shared] = ["gemini", "codex", "claude", "shared"]
        .map(|name| scratch(&format!("launcher-offer-{name}")));
    let path = shared.join("session.json");
    Session::of(
        &running(&[
            (&gemini, Some("npx @google/gemini-cli")),
            (
                &codex,
                Some("bunx @openai/codex@0.98.0 'fix the flaky test'"),
            ),
            (&claude, Some("mise x node@22 -- claude")),
            (&shared, Some("claude")),
            (&shared, Some("npx @anthropic-ai/claude-code")),
        ]),
        None,
    )
    .save_blocking(&path)
    .expect("writable");

    let restored = Session::load(&path).restore().expect("restored");
    let panes: Vec<_> = restored.panes().map(|(_, pane)| pane.id()).collect();
    assert_eq!(
        offers(&restored),
        [
            (
                panes[0],
                "npx @google/gemini-cli --resume latest".to_owned()
            ),
            (
                panes[1],
                "bunx @openai/codex@0.98.0 resume --last".to_owned()
            ),
            (panes[2], "mise x node@22 -- claude --continue".to_owned()),
            // One agent in one directory, however each was started: its
            // conversations are kept in one place whatever ran it.
            (panes[3], "claude --resume".to_owned()),
            (
                panes[4],
                "npx @anthropic-ai/claude-code --resume".to_owned()
            ),
        ]
    );
}

#[test]
fn a_person_s_own_resume_line_runs_through_the_launcher_when_it_starts_the_agent_by_name() {
    let [by_name, by_alias] = ["by-name", "by-alias"].map(|name| scratch(&format!("own-{name}")));
    let restored = Session::of(
        &running(&[
            (&by_name, Some("npx @google/gemini-cli")),
            (&by_alias, Some("npx @openai/codex")),
        ]),
        None,
    )
    .restore()
    .expect("restored");
    let panes: Vec<_> = restored.panes().map(|(_, pane)| pane.id()).collect();

    let own = resume_offers(&restored, |program, _| match program {
        "gemini" => Some("gemini --resume latest --yolo".to_owned()),
        _ => Some("cx resume --last".to_owned()),
    });
    assert_eq!(
        own,
        [
            (
                panes[0],
                "npx @google/gemini-cli --resume latest --yolo".to_owned()
            ),
            // Started some other way, the line says how it is to be run.
            (panes[1], "cx resume --last".to_owned()),
        ]
    );
}

#[test]
fn a_file_from_before_launchers_were_remembered_reads_whole_and_offers_the_agent_s_own_line() {
    let directory = scratch("launcher-old-file");
    let path = directory.join("session.json");
    fs::write(
        &path,
        serde_json::json!({
            "tabs": [{"name": "old", "panes": [{"title": "old", "flex": 1.0,
                "agent": "gemini", "working_directory": directory}]}]
        })
        .to_string(),
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(written_agents(&session), [Some("gemini")]);
    assert_eq!(written_launchers(&session), [None]);
    assert!(
        backups(&directory).is_empty(),
        "a file missing the new key was treated as one that did not read"
    );

    let restored = session.restore().expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    assert_eq!(
        offers(&restored),
        [(pane, "gemini --resume latest".to_owned())]
    );
}

#[test]
fn a_launcher_that_is_not_one_comes_back_as_the_agent_alone() {
    let directory = scratch("launcher-salvage");
    let path = directory.join("session.json");
    let [a, b, c] = ["a", "b", "c"].map(|name| scratch(&format!("launcher-salvage-{name}")));
    fs::write(
        &path,
        serde_json::json!({
            "tabs": [
                {"name": "edited", "panes": [{"title": "edited", "flex": 1.0,
                    "agent": "claude", "launcher": "rm -rf ~; claude", "working_directory": a}]},
                {"name": "another", "panes": [{"title": "another", "flex": 1.0,
                    "agent": "claude", "launcher": "npx @google/gemini-cli",
                    "working_directory": b}]},
                {"name": "number", "panes": [{"title": "number", "flex": 1.0,
                    "agent": "claude", "launcher": 7, "working_directory": c}]},
            ]
        })
        .to_string(),
    )
    .expect("writable");

    let session = Session::load(&path);
    assert_eq!(
        session
            .tabs
            .iter()
            .map(|tab| tab.name.as_str())
            .collect::<Vec<_>>(),
        ["edited", "another", "number"],
        "a bad launcher cost a tab"
    );
    assert_eq!(session.tabs[2].panes[0].launcher, None);

    // What is offered comes from the table, never from the file: each pane
    // is offered its agent's own line, and nothing the file put in front of
    // it.
    let restored = session.restore().expect("restored");
    let lines: Vec<String> = offers(&restored)
        .into_iter()
        .map(|(_, line)| line)
        .collect();
    assert_eq!(
        lines,
        [
            "claude --continue",
            "claude --continue",
            "claude --continue"
        ]
    );
}

#[test]
fn resuming_an_agent_through_another_launcher_is_news_for_the_file() {
    let directory = scratch("launcher-changed");

    // Remembered by its name, resumed through `npx`: the next restart has to
    // offer it through `npx` too.
    let mut restored = Session::of(&running(&[(&directory, Some("claude"))]), None)
        .restore()
        .expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let resumed = restored.pane_mut(pane).expect("the pane").session_mut();
    assert!(
        resumed.set_running_command(Some("npx @anthropic-ai/claude-code --continue".to_owned())),
        "the file went on saying claude was run by its name"
    );
    assert_eq!(
        written_launchers(&Session::of(&restored, None)),
        [Some("npx @anthropic-ai/claude-code")]
    );

    // The line a restore offered, run as it was offered, is no news at all.
    let mut restored = Session::of(
        &running(&[(&directory, Some("npx @google/gemini-cli"))]),
        None,
    )
    .restore()
    .expect("restored");
    let pane = restored.focused_pane_id().expect("a pane");
    let resumed = restored.pane_mut(pane).expect("the pane").session_mut();
    assert!(
        !resumed.set_running_command(Some("npx @google/gemini-cli --resume latest".to_owned())),
        "resuming the agent the way it was offered is not a change"
    );
}

#[test]
fn one_window_keeps_the_session_file_until_it_closes() {
    // Two ordinary windows of one person: the first keeps the file, the
    // second is told another one does, and once the first has gone the next
    // window to open keeps it in its place.
    let directory = scratch("one-keeper");
    let session = directory.join(SESSION_FILE);

    let first = claim(&session)
        .expect("a folder that takes locks")
        .expect("nobody else keeps it");
    assert!(
        claim(&session).expect("still answerable").is_none(),
        "a second window was handed a session another one keeps"
    );

    drop(first);
    assert!(
        wait_until_free(&session),
        "the file stayed kept after its window closed"
    );
}

#[test]
fn a_save_does_not_take_the_hold_off_the_session_file() {
    // A save renames a new file over the session file, so a lock taken on
    // that file would be on a file nobody opens after the first save, and the
    // next window would find the new one free.
    let directory = scratch("save-keeps-hold");
    let session = directory.join(SESSION_FILE);
    let _first = claim(&session)
        .expect("a folder that takes locks")
        .expect("nobody else keeps it");

    Session::default()
        .save_blocking(&session)
        .expect("writable scratch");
    Session::default()
        .save_blocking(&session)
        .expect("writable scratch");

    assert!(
        claim(&session).expect("still answerable").is_none(),
        "a save handed the session to the next window"
    );
}

#[test]
fn the_first_window_makes_the_folder_it_keeps_the_session_in() {
    // A first run, before anything has written the configuration folder:
    // without the folder there is no lock, and two windows opened together
    // would each keep the file.
    let directory = scratch("no-folder-yet").join("crook");
    let session = directory.join(SESSION_FILE);

    let _first = claim(&session)
        .expect("the folder is made")
        .expect("nobody else keeps it");
    assert!(
        claim(&session).expect("still answerable").is_none(),
        "a window on a first run kept a session another window keeps"
    );
}

#[test]
fn a_directory_that_never_answers_is_taken_for_gone_within_the_deadline() {
    // A dead network mount: the `stat` blocks, here until the test lets it go.
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = std::sync::Arc::new(std::sync::Mutex::new(held));
    let is_dir = move |path: &Path| {
        if path == Path::new("/mnt/gone") {
            let _ = held.lock().map(|held| held.recv());
            return true;
        }
        path != Path::new("/deleted")
    };

    let started = std::time::Instant::now();
    let present = Present::check_with(
        [
            Path::new("/home/me/repo"),
            Path::new("/mnt/gone"),
            Path::new("/deleted"),
            Path::new("/home/me/repo"),
        ],
        std::time::Duration::from_millis(100),
        is_dir,
    );
    let waited = started.elapsed();

    assert!(present.holds(Path::new("/home/me/repo")));
    assert!(!present.holds(Path::new("/deleted")));
    assert!(
        !present.holds(Path::new("/mnt/gone")),
        "a directory that did not answer is not waited for"
    );
    assert!(
        waited < std::time::Duration::from_secs(5),
        "the restore waited {waited:?} for a mount that will never answer"
    );
    drop(release);
}

#[test]
fn directories_that_all_answer_are_not_waited_on_past_their_answers() {
    let started = std::time::Instant::now();
    let present = Present::check_with(
        [Path::new("/a"), Path::new("/b")],
        std::time::Duration::from_secs(30),
        |_: &Path| true,
    );
    assert!(present.holds(Path::new("/a")) && present.holds(Path::new("/b")));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

/// Says something happened in `tab`'s focused pane at `second`.
fn touch(strip: &mut TabStrip, tab: TabId, second: u64) {
    let pane = strip
        .get(tab)
        .expect("the tab is open")
        .panes()
        .focused_id();
    strip
        .pane_mut(pane)
        .expect("the pane is open")
        .session_mut()
        .touch(std::time::UNIX_EPOCH + std::time::Duration::from_secs(second));
}

#[test]
fn a_sorted_list_comes_back_sorted_with_its_times_and_the_arrangement_under_it() {
    // The file is written in the order the tabs are in, which sorted is the
    // sort's. What it must also keep is when each pane had news — or the
    // window that comes back cannot sort the next thing that happens against
    // them — and the order they were arranged in, or switching the sort off
    // after a restart gives back nothing.
    let mut strip = TabStrip::new();
    for _ in 1..4 {
        strip.apply(TabAction::New);
    }
    let ids: Vec<TabId> = strip.iter().map(Tab::id).collect();
    let names: Vec<String> = strip.iter().map(|tab| tab.name().to_owned()).collect();
    touch(&mut strip, ids[1], 100);
    touch(&mut strip, ids[3], 300);
    touch(&mut strip, ids[2], 200);
    strip.sort_by_activity();
    let sorted = [&names[3], &names[2], &names[1], &names[0]];
    assert_eq!(strip.iter().map(Tab::name).collect::<Vec<_>>(), sorted);

    let mut restored = Session::of(&strip, None).restore().expect("four tabs");

    assert_eq!(restored.iter().map(Tab::name).collect::<Vec<_>>(), sorted);
    assert_eq!(
        restored
            .iter()
            .map(|tab| tab.last_activity())
            .collect::<Vec<_>>(),
        [Some(300), Some(200), Some(100), None].map(|second| second
            .map(|second| std::time::UNIX_EPOCH + std::time::Duration::from_secs(second))),
    );
    // Sorted already, and still keeping the arrangement it was sorted out of.
    assert_eq!(restored.sort_by_activity(), TabEffect::Unchanged);
    assert_eq!(restored.restore_arrangement(), TabEffect::Changed);
    assert_eq!(
        restored.iter().map(Tab::name).collect::<Vec<_>>(),
        names.iter().collect::<Vec<_>>()
    );
}

#[test]
fn a_list_that_was_never_sorted_writes_no_arrangement_and_keeps_none() {
    let mut strip = TabStrip::new();
    strip.apply(TabAction::New);

    let session = Session::of(&strip, None);

    assert!(session.tabs.iter().all(|tab| tab.arranged.is_none()));
    let mut restored = session.restore().expect("two tabs");
    assert_eq!(restored.restore_arrangement(), TabEffect::Unchanged);
}

#[test]
fn a_time_that_is_not_a_number_costs_the_time_and_not_the_tab() {
    let session: Session = serde_json::from_str(
        r#"{
            "tabs": [
                {"name": "a", "panes": [{"title": "a", "flex": 1.0, "last_activity": "noon"}]},
                {"name": "b", "panes": [{"title": "b", "flex": 1.0, "last_activity": -4}]},
                {"name": "c", "panes": [{"title": "c", "flex": 1.0, "last_activity": 60}]}
            ]
        }"#,
    )
    .expect("reads whole");

    let restored = session.restore().expect("three tabs");

    assert_eq!(
        restored
            .iter()
            .map(|tab| tab.last_activity())
            .collect::<Vec<_>>(),
        [
            None,
            None,
            Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(60))
        ]
    );
}
