use leptos::prelude::document;

pub mod library;
pub mod search;
pub mod settings;
pub mod statistics;
pub mod privacy;
pub mod home;
pub mod play;
pub mod instance_detail;
pub mod yaminabe;

/// Show a page from its top, as the one before may have been scrolled down.
fn scroll_to_top() {
    if let Ok(Some(main)) = document().query_selector("main") {
        main.set_scroll_top(0);
    }
}
