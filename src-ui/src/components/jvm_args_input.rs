use bamboo_css_macro::{css, cx};
use leptos::prelude::*;
use leptos::{component, view, IntoView};

/// The "JVM Arguments" field of a form, as `jvm_args`. It grows with its text.
///
/// A text area cannot colour its text, so its own is transparent, and the same text
/// lies coloured on top, where the mouse goes through it.
#[component]
pub fn JvmArgsInput(default_value: String, placeholder: &'static str) -> impl IntoView {
    let text = RwSignal::new(default_value.clone());
    let field = css! {
        display: grid;
        background-color: var(--secondary-color);
        border-radius: 8px;
    };
    // Both texts must break their lines at the same places.
    let layer = css! {
        grid-area: 1 / 1;
        box-sizing: border-box;
        width: 100%;
        min-width: 0;
        min-height: 80px;
        margin: 0;
        padding: 10px 14px;
        border: 1px solid transparent;
        font-family: monospace;
        font-size: 0.88rem;
        font-weight: normal;
        line-height: 1.5;
        letter-spacing: normal;
        white-space: pre-wrap;
        overflow-wrap: anywhere;
    };
    let input = css! {
        border-radius: 8px;
        background-color: transparent;
        color: transparent;
        caret-color: var(--text-color);
        resize: none;
        overflow: hidden;
        &::placeholder { color: var(--text-color); opacity: 0.6; }
        &::selection { color: transparent; background-color: rgb(58 158 95 / 0.22); }
        &:focus { outline: none; border-color: #3a9e5f; }
    };
    let colors = css! { z-index: 1; pointer-events: none; };
    // The placeholder makes the field high enough for itself.
    let hidden = css! { visibility: hidden; };
    let colored = move || text.with(|text| {
        if text.is_empty() {
            return view! { <span class=hidden>{placeholder}</span> }.into_any();
        }
        pieces(text)
            .into_iter()
            .map(|(color, piece)| view! { <span style:color=color>{piece.to_string()}</span> })
            .collect_view()
            .into_any()
    });

    view! {
        <div class=field>
            <textarea
                class=cx!(layer, input)
                name="jvm_args"
                placeholder=placeholder
                spellcheck="false"
                prop:value=default_value
                on:input=move |ev| text.set(event_target_value(&ev))
            />
            // The last character gives a line break at the end its line.
            <div class=cx!(layer, colors) aria-hidden="true">{colored}"\u{200b}"</div>
        </div>
    }
}

/// `args` cut into pieces with their colour: an argument's name by its kind, and its value,
/// from the `=` on, as plain text. Split at the same places as for the launch, where a space
/// in double quotes does not end an argument.
fn pieces(args: &str) -> Vec<(&'static str, &str)> {
    let mut quoted = false;
    args.split_inclusive(move |c: char| {
        quoted ^= c == '"';
        c.is_whitespace() && !quoted
    })
    .flat_map(|arg| {
        let (name, value) = arg.split_at(arg.find('=').unwrap_or(arg.len()));
        let flag = name.trim_start_matches('"');
        let color = if ["-Xms", "-Xmx", "-Xmn", "-Xss"].iter().any(|memory| flag.starts_with(memory)) {
            "var(--jvm-memory-color)"
        } else if flag.starts_with("-XX:") {
            "var(--jvm-option-color)"
        } else if flag.starts_with("-D") {
            "var(--jvm-property-color)"
        } else {
            "inherit"
        };
        [(color, name), ("inherit", value)]
    })
    .filter(|(_, piece)| !piece.is_empty())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::pieces;

    #[test]
    fn arguments_are_colored_by_kind_and_no_text_is_lost() {
        let args = "-Xmx4G  -XX:+UseG1GC\n\"-Dpath=C:\\My Games\\x\" -XX:A=2 -ea ";
        let pieces = pieces(args);
        assert_eq!(pieces.iter().map(|(_, piece)| *piece).collect::<String>(), args);

        let colored: Vec<_> = pieces
            .into_iter()
            .filter(|(_, piece)| !piece.trim().is_empty())
            .map(|(color, piece)| (color.trim_start_matches("var(--jvm-").trim_end_matches("-color)"), piece.trim()))
            .collect();
        assert_eq!(colored, [
            ("memory", "-Xmx4G"),
            ("option", "-XX:+UseG1GC"),
            ("property", "\"-Dpath"),
            ("inherit", "=C:\\My Games\\x\""),
            ("option", "-XX:A"),
            ("inherit", "=2"),
            ("inherit", "-ea"),
        ]);
    }
}
