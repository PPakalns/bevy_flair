use bevy::prelude::*;
use bevy_flair::prelude::*;

mod test_app;
mod unique_name;

use test_app::*;
use unique_name::*;

const CODE_COLOR: Color = Color::srgb(0.0, 1.0, 0.0);

fn text_color(app: &App, name: &str) -> Srgba {
    let TextColor(color) = app.get_by_unique_name(name);
    color.to_srgba()
}

/// `-bevy-ignore` keeps code-owned values as code set them.
/// Any warning (like "Cannot set property … to None") fails the test.
#[test]
fn ignored_property_is_never_written() {
    include_test_css!("ignore.css");

    let mut app = test_app();

    let _filter_guard = set_panic_on_warn_filter(|_, message| {
        !message.contains("`system_font_discovery` feature is not enabled")
    });

    let style_sheet = app
        .world()
        .resource::<AssetServer>()
        .load_style_sheet("ignore.css");
    let root = app
        .world_mut()
        .spawn((
            Node::default(),
            UniqueName::new("root"),
            ClassList::new("dark"),
            Styled::StyleSheet(style_sheet),
        ))
        .id();

    app.world_mut().spawn((
        Text::new("code"),
        UniqueName::new("code"),
        ClassList::new("code"),
        TextColor(CODE_COLOR),
        ChildOf(root),
    ));
    app.world_mut()
        .spawn((Text::new("plain"), UniqueName::new("plain"), ChildOf(root)));
    app.world_mut().spawn((
        Text::new("switch"),
        UniqueName::new("switch"),
        ClassList::new("colored"),
        ChildOf(root),
    ));

    app.update();
    app.update();

    // First frames: code colour is kept, others get the stylesheet value.
    assert_eq!(text_color(&app, "code"), CODE_COLOR.to_srgba());
    assert_eq!(
        text_color(&app, "plain"),
        Color::srgb(0.0, 0.0, 1.0).to_srgba()
    );
    assert_eq!(
        text_color(&app, "switch"),
        Color::srgb(1.0, 0.0, 0.0).to_srgba()
    );

    // A change on an ancestor re-resolves the children; the ignored one is still untouched.
    // Starts from `dark`, because an ancestor *gaining* a class that a descendant selector
    // needs is not detected yet: the ancestor bloom filter rejects `.dark text` early, so
    // the ancestor never gets `RECALCULATE_DESCENDANTS`.
    app.entity_mut_by_unique_name("root")
        .insert(ClassList::new("light"));
    app.update();

    assert_eq!(text_color(&app, "code"), CODE_COLOR.to_srgba());
    assert_eq!(
        text_color(&app, "plain"),
        Color::srgb(1.0, 1.0, 1.0).to_srgba()
    );

    // Switching from a value to ignore keeps the last value; nothing resets it.
    app.entity_mut_by_unique_name("switch")
        .insert(ClassList::new("colored code"));
    app.update();
    assert_eq!(
        text_color(&app, "switch"),
        Color::srgb(1.0, 0.0, 0.0).to_srgba()
    );

    // Code can now own it.
    app.entity_mut_by_unique_name("switch")
        .insert(TextColor(CODE_COLOR));
    app.update();
    app.update();
    assert_eq!(text_color(&app, "switch"), CODE_COLOR.to_srgba());

    // Switching back from ignore to a value applies it as usual.
    app.entity_mut_by_unique_name("switch")
        .insert(ClassList::new("colored"));
    app.update();
    assert_eq!(
        text_color(&app, "switch"),
        Color::srgb(1.0, 0.0, 0.0).to_srgba()
    );
}
