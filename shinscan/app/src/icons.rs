//! Icons rune-kit doesn't have, drawn on its 16-unit grid with the same 1-unit stroke.

use rune::Icon;

macro_rules! icon {
    ($name:ident, $id:literal, $($body:literal),+) => {
        pub static $name: Icon = Icon { name: $id, view: 16.0, body: concat!($($body),+) };
    };
}

// A quarter-circle arrow turning left / right.
icon!(ROTATE_LEFT, "ss-rotate-left", r#"<path d="M5.5 4.5H2.5V1.5" "#, r#"stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M2.8 4.3A6 6 0 1 1 2 8.5" stroke="currentColor" stroke-linecap="round" fill="none"/>"#);
icon!(ROTATE_RIGHT, "ss-rotate-right", r#"<path d="M10.5 4.5H13.5V1.5" "#, r#"stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M13.2 4.3A6 6 0 1 0 14 8.5" stroke="currentColor" stroke-linecap="round" fill="none"/>"#);
icon!(TRASH, "ss-trash", r#"<path d="M2.5 4.5H13.5M6 4.5V2.5H10V4.5M4 4.5L4.7 13.5H11.3L12 4.5M6.8 7V11M9.2 7V11" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(HAND, "ss-hand", r#"<path d="M5 8.5V3.5C5 2.9 5.4 2.5 6 2.5S7 2.9 7 3.5V7.5M7 7V2.5C7 1.9 7.4 1.5 8 1.5S9 1.9 9 2.5V7.5M9 7V3.5C9 2.9 9.4 2.5 10 2.5S11 2.9 11 3.5V8.5M11 6.5C11 5.9 11.4 5.5 12 5.5S13 5.9 13 6.5V9.5C13 12.3 11.2 14.5 8.5 14.5C6.7 14.5 5.6 13.6 4.6 12.3L2.8 9.8C2.4 9.3 2.5 8.6 3 8.3C3.5 8 4.1 8.1 4.5 8.6L5 9.3" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(SETTINGS, "ss-settings", r#"<circle cx="8" cy="8" r="2" stroke="currentColor" fill="none"/><path d="M8 1.5V3M8 13V14.5M1.5 8H3M13 8H14.5M3.4 3.4L4.5 4.5M11.5 11.5L12.6 12.6M3.4 12.6L4.5 11.5M11.5 4.5L12.6 3.4" stroke="currentColor" stroke-linecap="round" fill="none"/><circle cx="8" cy="8" r="4.5" stroke="currentColor" fill="none"/>"#);
icon!(COMPARE, "ss-compare", r#"<rect x="2" y="2.5" width="12" height="11" rx="1" stroke="currentColor" fill="none"/><path d="M8 1V15" stroke="currentColor" stroke-linecap="round"/><path d="M8 2.5H13C13.6 2.5 14 2.9 14 3.5V12.5C14 13.1 13.6 13.5 13 13.5H8Z" fill="currentColor" opacity="0.35"/>"#);
icon!(ARROW_UP, "ss-arrow-up", r#"<path d="M8 13.5V2.5M3.5 7L8 2.5L12.5 7" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(ARROW_DOWN, "ss-arrow-down", r#"<path d="M8 2.5V13.5M3.5 9L8 13.5L12.5 9" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(SCAN, "ss-scan", r#"<path d="M2 5V3C2 2.4 2.4 2 3 2H5M11 2H13C13.6 2 14 2.4 14 3V5M14 11V13C14 13.6 13.6 14 13 14H11M5 14H3C2.4 14 2 13.6 2 13V11M2 8H14" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(EXPORT, "ss-export", r#"<path d="M8 10V1.5M5 4.5L8 1.5L11 4.5M3.5 7.5H2.5V14.5H13.5V7.5H12.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
