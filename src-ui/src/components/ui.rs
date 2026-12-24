pub mod button;
pub mod dropdown;
pub mod input;
pub mod modal;
pub mod segmented;
pub mod skeletons;
pub mod switch;
pub mod tabbar;
pub mod toast;
pub mod version_list;

pub use button::*;
pub use dropdown::*;
pub use input::*;
pub use modal::*;
pub use segmented::*;
pub use skeletons::*;
pub use switch::*;
pub use tabbar::*;
pub use toast::*;
pub use version_list::*;

use bamboo_css_macro::css;
use leptos::prelude::*;
use leptos::{component, view, IntoView};

// ── Form control CSS helpers ───────────────────────────────────────────────────
//
// Returns a `&'static str` class name so callers keep full control over the
// element's other attributes (type, placeholder, on:input, on:change, etc.):
//
//   <input class=input_class() type="text" prop:value=... on:input=... />
//   <select class=select_class() on:change=...> ... </select>

pub fn input_class() -> &'static str {
    css! {
        background-color: var(--secondary-color);
        color: var(--text-color);
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
        padding: 10px 14px;
        font-size: 0.9rem;
        font-family: inherit;
        width: 100%;
        box-sizing: border-box;
        &:focus {
            outline: none;
            border-color: #3a9e5f;
        }
    }
}

pub fn select_class() -> &'static str {
    css! {
        background-color: var(--secondary-color);
        color: var(--text-color);
        border: 1px solid var(--secondary-color);
        border-radius: 8px;
        padding: 10px 14px;
        font-size: 0.9rem;
        font-family: inherit;
        width: 100%;
        box-sizing: border-box;
        cursor: pointer;
        &:focus {
            outline: none;
            border-color: #3a9e5f;
        }
    }
}

/// Render a byte count for a file listing: GB above a gigabyte, MB above a
/// megabyte, KB above a kilobyte, raw bytes below that.
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// Vertical flex stack for a group of form fields (gap 16 px).
#[component]
pub fn FormFields(
    #[prop(optional)] style: &'static str,
    children: Children,
) -> impl IntoView {
    let class = css! {
        display: flex;
        flex-direction: column;
        gap: 16px;
    };
    view! { <div class=class style=style>{children()}</div> }
}

/// A labelled form field: label on top, input control below (gap 6 px).
/// Pass `uppercase=true` to render the label in small-caps style.
#[component]
pub fn FormField(
    label: &'static str,
    #[prop(optional)] uppercase: bool,
    children: Children,
) -> impl IntoView {
    let field_class = css! {
        display: flex;
        flex-direction: column;
        gap: 6px;
    };
    let label_class = css! {
        font-size: 0.82rem;
        font-weight: 600;
        opacity: 0.7;
    };
    let label_upper_class = css! {
        font-size: 0.82rem;
        font-weight: 600;
        opacity: 0.7;
        text-transform: uppercase;
    };
    view! {
        <div class=field_class>
            <label class=if uppercase { label_upper_class } else { label_class }>{label}</label>
            {children()}
        </div>
    }
}
