use bevy::prelude::*;
use bevy_flair::prelude::*;

mod test_app;
mod unique_name;

use test_app::*;
use unique_name::*;

macro_rules! assert_contents_eq {
    ($app:ident, $name:literal, $expected_contents:expr) => {{
        let name = $name;
        let TextSpan(contents) = $app.get_by_unique_name(name);

        assert_eq!(
            contents, $expected_contents,
            "Entity '{name}' contents mismatch"
        );
    }};
}

fn root(name: &'static str) -> impl Scene {
    bsn! {
        Text
        UniqueName(name)
    }
}

fn t(name: &'static str) -> impl Scene {
    bsn! {
        TextSpan
        UniqueName(name)
    }
}

/// `root` vars change while `d` (a descendant of `m`) needs its style recalculated, so `m` is
/// visited only as a pass-through ancestor. `s`, a sibling of `d` that is not dirty itself,
/// must still see the new var value.
#[test]
fn var_change_reaches_descendants_of_pass_through_ancestors() {
    include_test_css!("vars.css");

    fn scene() -> impl Scene {
        bsn! {
            @root("root")
            Styled::StyleSheet("vars.css")
            ClassList::new("define-a")
            Children [
                @t("m")
                Children [
                    @t("d")
                    --
                    @t("s")
                    ClassList::new("content-from-var")
                ]
            ]
        }
    }

    let mut app = test_app();
    app.world_mut().spawn_scene(scene()).unwrap();
    app.update();

    assert_contents_eq!(app, "s", "a");

    app.entity_mut_by_unique_name("root")
        .insert(ClassList::new("define-b"));
    app.entity_mut_by_unique_name("d")
        .insert(ClassList::new("make-dirty"));
    app.update();

    assert_contents_eq!(app, "s", "b");
}

/// An intermediate entity starts / stops defining vars. Its descendants are not dirty
/// themselves, but their nearest var ancestor changes.
#[test]
fn intermediate_entity_gains_and_loses_vars() {
    include_test_css!("vars.css");

    fn scene() -> impl Scene {
        bsn! {
            @root("root")
            Styled::StyleSheet("vars.css")
            ClassList::new("define-a")
            Children [
                @t("m")
                Children [
                    @t("n")
                    Children [
                        @t("s")
                        ClassList::new("content-from-var")
                    ]
                ]
            ]
        }
    }

    let mut app = test_app();
    app.world_mut().spawn_scene(scene()).unwrap();
    app.update();

    assert_contents_eq!(app, "s", "a");

    app.entity_mut_by_unique_name("m")
        .insert(ClassList::new("define-b"));
    app.update();

    assert_contents_eq!(app, "s", "b");

    app.entity_mut_by_unique_name("m")
        .insert(ClassList::new("no-vars"));
    app.update();

    assert_contents_eq!(app, "s", "a");
}

/// `parent` loses its vars through a style sheet change (which resets it). `child` has its
/// own style sheet, so it is not reset, but must still pick up the var from `grand`.
#[test]
fn vars_removed_by_reset_are_propagated() {
    include_test_css!("vars.css", "vars_empty.css");

    fn scene() -> impl Scene {
        bsn! {
            @root("grand")
            Styled::StyleSheet("vars.css")
            ClassList::new("define-grand")
            Children [
                @t("parent")
                Styled::StyleSheet("vars.css")
                ClassList::new("define-parent")
                Children [
                    @t("child")
                    Styled::StyleSheet("vars.css")
                    ClassList::new("content-from-var")
                ]
            ]
        }
    }

    let mut app = test_app();
    app.world_mut().spawn_scene(scene()).unwrap();
    app.update();

    assert_contents_eq!(app, "child", "parent");

    let empty_style_sheet = app
        .world()
        .resource::<AssetServer>()
        .load_style_sheet("vars_empty.css");
    app.entity_mut_by_unique_name("parent")
        .insert(Styled::new(empty_style_sheet));
    app.update();
    app.update();

    assert_contents_eq!(app, "child", "grand");
}
