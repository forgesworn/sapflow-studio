//! Exercise the generated accessibility tree without a display, device or server.
use super::*;
use accesskit::{Action, Node, Role, Toggled, TreeUpdate};

pub(crate) const SAMPLE: &str = "fixture-mask-123";
pub(crate) const MIN_VIEWPORT: Vec2 = vec2(930., 580.);

pub(crate) fn render(draw: impl FnMut(&Context)) -> TreeUpdate {
    render_at(vec2(1170., 736.), draw)
}

pub(crate) fn render_at(size: Vec2, draw: impl FnMut(&Context)) -> TreeUpdate {
    render_at_scale(size, 1., draw)
}

fn render_at_scale(size: Vec2, scale: f32, mut draw: impl FnMut(&Context)) -> TreeUpdate {
    let ctx = Context::default();
    let _style = Studio::new(&ctx);
    ctx.enable_accesskit();
    let mut frame = || {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        input
            .viewports
            .entry(ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(scale);
        let update = ctx
            .run(input, &mut draw)
            .platform_output
            .accesskit_update
            .expect("The desktop must emit AccessKit updates");
        assert!(!format!("{update:?}").contains(SAMPLE));
        assert_eq!(ctx.pixels_per_point(), scale);
        update
    };
    // The modal first measures its content and then moves into place.
    frame();
    frame();
    frame()
}

pub(crate) fn control<'a>(tree: &'a TreeUpdate, role: Role, label: &str) -> &'a Node {
    tree.nodes
        .iter()
        .map(|(_, node)| node)
        .find(|node| {
            node.role() == role && node.label().and_then(|s| s.lines().next()) == Some(label)
        })
        .unwrap_or_else(|| panic!("Missing {role:?} named {label}"))
}

pub(crate) fn button<'a>(tree: &'a TreeUpdate, name: &str, enabled: bool) -> &'a Node {
    let node = control(tree, Role::Button, name);
    assert_eq!(
        node.is_disabled(),
        !enabled,
        "Unexpected disabled state for {name}"
    );
    if enabled {
        assert!(
            node.supports_action(Action::Click),
            "Button {name} is not clickable"
        );
    }
    node
}

pub(crate) fn checkbox<'a>(tree: &'a TreeUpdate, name: &str, checked: bool) -> &'a Node {
    let node = control(tree, Role::CheckBox, name);
    assert!(!node.is_disabled(), "Checkbox {name} is disabled");
    assert!(
        node.supports_action(Action::Click),
        "Checkbox {name} is not clickable"
    );
    let expected = if checked {
        Toggled::True
    } else {
        Toggled::False
    };
    assert_eq!(
        node.toggled(),
        Some(expected),
        "Unexpected toggle state for {name}"
    );
    node
}

pub(crate) fn within(node: &Node, size: Vec2, name: &str) {
    let bounds = node
        .bounds()
        .unwrap_or_else(|| panic!("Missing AccessKit bounds for {name}"));
    assert!(
        bounds.x0 >= 0.
            && bounds.y0 >= 0.
            && bounds.x1 <= f64::from(size.x)
            && bounds.y1 <= f64::from(size.y)
            && bounds.x1 > bounds.x0
            && bounds.y1 > bounds.y0,
        "{name} bounds {bounds:?} overflow {size:?}"
    );
}

pub(crate) fn field(tree: &TreeUpdate, name: &str, value: &str) {
    assert_eq!(control(tree, Role::TextInput, name).value(), Some(value));
}

pub(crate) fn password(tree: &TreeUpdate, name: &str) {
    password_secret(tree, name, SAMPLE);
}

pub(crate) fn password_secret(tree: &TreeUpdate, name: &str, secret: &str) {
    assert!(!secret.is_empty());
    assert!(!format!("{tree:?}").contains(secret));
    let node = control(tree, Role::PasswordInput, name);
    let mask = "•".repeat(secret.chars().count());
    assert_eq!(node.value(), Some(mask.as_str()));
    // Assistive technology can also navigate the underlying text runs.
    let runs: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(id, child)| node.children().contains(id) && child.role() == Role::TextRun)
        .collect();
    assert!(!runs.is_empty(), "Missing masked text run for {name}");
    let combined: String = runs.iter().filter_map(|(_, child)| child.value()).collect();
    assert_eq!(combined, mask);
}

#[test]
fn accesskit_session_buttons_are_named_and_actionable() {
    for size in [MIN_VIEWPORT, vec2(1920., 1080.)] {
        for scale in [1., 1.5, 2.] {
            let mut studio = Studio::new(&Context::default());
            // Demo screenshots disable Start. Check the actual first-use controls too.
            let desk = render_at_scale(size, scale, |ctx| {
                TopBottomPanel::top("tools")
                    .exact_height(56.)
                    .frame(Frame::NONE.inner_margin(Margin::symmetric(15, 0)))
                    .show(ctx, |ui| studio.header(ui));
            });
            for name in ["Start a session", "Open / Import OBS", "Connect OBS"] {
                within(button(&desk, name, true), size, name);
            }
            studio.dialog = Some(Dialog::Start);
            let tree = render_at_scale(size, scale, |ctx| studio.modal(ctx));
            for name in ["Gig", "Podcast", "Broadcast", "Repair a WAV", "Cancel"] {
                within(button(&tree, name, true), size, name);
            }
            assert!(studio.camera.is_none() && studio.audio.session.is_none());
            assert!(studio.monitor.is_none());
        }
    }
}

#[test]
fn accesskit_cue_label_survives_typing_and_obs_password_is_masked() {
    let mut studio = Studio::new(&Context::default());
    studio.cue = "Second song".into();
    let tree = render_at(MIN_VIEWPORT, |ctx| {
        CentralPanel::default().show(ctx, |ui| studio.cues(ui));
    });
    field(&tree, "Act or cue name", "Second song");
    studio.dialog = Some(Dialog::Connect);
    let empty_tree = render_at(MIN_VIEWPORT, |ctx| studio.modal(ctx));
    control(&empty_tree, Role::PasswordInput, "OBS WebSocket password");
    within(
        button(&empty_tree, "Connect", true),
        MIN_VIEWPORT,
        "Connect",
    );
    within(button(&empty_tree, "Cancel", true), MIN_VIEWPORT, "Cancel");
    studio.field = SAMPLE.into();
    let tree = render_at(MIN_VIEWPORT, |ctx| studio.modal(ctx));
    field(&tree, "OBS WebSocket port", "4455");
    password(&tree, "OBS WebSocket password");
    within(button(&tree, "Connect", true), MIN_VIEWPORT, "Connect");
    within(button(&tree, "Cancel", true), MIN_VIEWPORT, "Cancel");
    assert!(studio.monitor.is_none());
}

#[test]
fn accesskit_name_dialogs_keep_labels_and_actions_within_min_viewport() {
    let mut studio = Studio::new(&Context::default());
    for (dialog, action) in [(Dialog::New, "Create show"), (Dialog::Add, "Add scene")] {
        studio.field.clear();
        studio.dialog = Some(dialog);
        let empty = render_at(MIN_VIEWPORT, |ctx| studio.modal(ctx));
        control(&empty, Role::TextInput, "Name");
        within(button(&empty, action, false), MIN_VIEWPORT, action);
        within(button(&empty, "Cancel", true), MIN_VIEWPORT, "Cancel");
        studio.field = "Opening set".into();
        let filled = render_at(MIN_VIEWPORT, |ctx| studio.modal(ctx));
        field(&filled, "Name", "Opening set");
        within(button(&filled, action, true), MIN_VIEWPORT, action);
        within(button(&filled, "Cancel", true), MIN_VIEWPORT, "Cancel");
    }
}
