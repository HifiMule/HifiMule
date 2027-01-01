//! What lies under the pointer stays readable.

mod support;

use std::sync::Arc;

use cpui_test::{Harness, Role};
use hifimule_cpui::theme;
use support::{Fake, Screens, idle, open, open_library, sees_soon, setup};

type App = Harness<Screens>;

/// The contrast between what is under the pointer and the words on it, as WCAG counts it.
fn contrast_under_the_pointer(harness: &mut App, role: Role, name: &str) -> f32 {
    harness.hover(role, name);
    harness.settle();
    let rect = harness.get(role, name).rect();
    let drawn = harness.snapshot();
    // Beside the words, clear of the round corners.
    let (x, y) = ((rect.x + 3.0) as u32, (rect.y + rect.h / 2.0) as u32);
    let ground = drawn.pixels[(y * drawn.width + x) as usize].to_be_bytes();
    let light = |channels: [f32; 3]| {
        let [red, green, blue] = channels.map(|channel| match channel {
            c if c <= 0.04045 => c / 12.92,
            c => ((c + 0.055) / 1.055).powf(2.4),
        });
        0.2126 * red + 0.7152 * green + 0.0722 * blue + 0.05
    };
    let ink = light([theme::INK.r, theme::INK.g, theme::INK.b]);
    let ground = light([ground[1], ground[2], ground[3]].map(|channel| f32::from(channel) / 255.0));
    (ink / ground).max(ground / ink)
}

fn is_readable(harness: &mut App, role: Role, name: &str) {
    let contrast = contrast_under_the_pointer(harness, role, name);
    assert!(contrast >= 4.5, "{name}: a contrast of {contrast:.2}");
}

#[test]
fn a_tab_of_the_library() {
    let mut harness = open(&Arc::new(Fake::default()), setup(1280, 860));
    is_readable(&mut harness, Role::Button, "Recently Added");
}

#[test]
fn an_entry_of_a_menu() {
    let mut harness = open(&Arc::new(Fake::default()), setup(1280, 860));
    harness.secondary_click(Role::Label, "Artist 1");
    harness.settle();
    is_readable(&mut harness, Role::MenuItem, "Add to playlist…");
}

#[test]
fn a_choice_of_a_list() {
    let mut harness = open(&Arc::new(Fake::with_servers(&[])), setup(1280, 860));
    idle(&mut harness);
    let list = harness.only(Role::ComboBox);
    let list = list.name().unwrap().to_owned();
    harness.click(Role::ComboBox, &list);
    harness.settle();
    is_readable(&mut harness, Role::ListBoxOption, "Jellyfin");
}

#[test]
fn a_button_that_stays_pressed() {
    let mut harness = open(&Arc::new(Fake::default()), setup(1280, 860));
    is_readable(&mut harness, Role::Button, "List view");
}

#[test]
fn a_section_that_unfolds() {
    let mut harness = open_library(&Arc::new(Fake::default()), setup(1280, 860));
    sees_soon(&mut harness, "1 managed | 1 protected");
    is_readable(&mut harness, Role::Button, "DEVICE FOLDERS");
}
