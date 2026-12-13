//! Icons rune-kit doesn't have, drawn on its 16-unit grid with the same 1-unit stroke.

use rune::Icon;

macro_rules! icon {
    ($name:ident, $id:literal, $($body:literal),+) => {
        pub static $name: Icon = Icon { name: $id, view: 16.0, body: concat!($($body),+) };
    };
}

icon!(SUN, "ss-sun", r#"<circle cx="8" cy="8" r="3" stroke="currentColor" fill="none"/><path d="M8 1V2.5M8 13.5V15M1 8H2.5M13.5 8H15M3 3L4 4M12 12L13 13M3 13L4 12M12 4L13 3" stroke="currentColor" stroke-linecap="round"/>"#);
icon!(MOON, "ss-moon", r#"<path d="M14 9A6.2 6.2 0 0 1 7 2A6.1 6.1 0 1 0 14 9Z" stroke="currentColor" stroke-linejoin="round" fill="none"/>"#);
icon!(DISPLAY, "ss-display", r#"<rect x="1.5" y="2" width="13" height="9.5" rx="1.5" stroke="currentColor" fill="none"/><path d="M8 12V14M5 14H11" stroke="currentColor" stroke-linecap="round"/>"#);
icon!(LEFT, "ss-left", r#"<path d="M13.5 8H2.5M7 3.5L2.5 8L7 12.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(RIGHT, "ss-right", r#"<path d="M2.5 8H13.5M9 3.5L13.5 8L9 12.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

// Two clockwise arcs and arrowheads, distinct from the single-arrow page turns.
icon!(REFRESH, "ss-refresh", r#"<path d="M14 2.5V6H10.5M14 6A6.2 6.2 0 0 0 2.2 6M2 13.5V10H5.5M2 10A6.2 6.2 0 0 0 13.8 10" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#);

// A brush: handle, ferrule and a bristle tip.
icon!(BRUSH, "ss-brush", r#"<path d="M14.5 1.5L8 8M9.5 9.5L6.5 6.5M6.5 6.5C4.5 6.5 3.5 7.5 3.5 9.5C3.5 11.5 2.5 12.5 1.5 13.5C3.5 14.5 7.5 14.5 8.5 12.5C9.2 11.2 9.5 10.5 9.5 9.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

icon!(ERASER, "ss-eraser", r#"<path d="M1.5 10L10 1.5L14.5 6L6.5 14H5.5ZM5 6.5L9.5 11M6 14H14.5" stroke="currentColor" stroke-linejoin="round" fill="none"/>"#);
icon!(RECTANGLE, "ss-box", r#"<rect x="1.5" y="3" width="13" height="10" rx="1" stroke="currentColor" fill="none"/>"#);
icon!(CORNERS, "ss-four", r#"<path d="M4 3L12 3L14 13H2Z" stroke="currentColor" fill="none"/><g fill="currentColor"><circle cx="4" cy="3" r="1.6"/><circle cx="12" cy="3" r="1.6"/><circle cx="14" cy="13" r="1.6"/><circle cx="2" cy="13" r="1.6"/></g>"#);

// A page with a blacked-out line.
icon!(REDACT, "ss-redact", r#"<path d="M3.5 1.5H10L12.5 4V14.5H3.5Z" stroke="currentColor" stroke-linejoin="round" fill="none"/><rect x="5" y="7" width="6" height="2.5" fill="currentColor"/><path d="M5.5 11.5H10.5M5.5 4.5H8" stroke="currentColor" stroke-linecap="round"/>"#);

// Two crossing corner brackets.
icon!(CROP, "ss-crop", r#"<path d="M4 1.5V12H14.5M1.5 4H12V14.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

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

// Photoshop-style black / grey / white point eyedropper pipettes:
// solid bulb + collar + diagonal glass tube tapering to bottom-left tip, with barrel fill indicating tone.
icon!(EYEDROPPER_BLACK, "ss-drop-black", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="currentColor" stroke="currentColor" stroke-linejoin="round"/>"#);
icon!(EYEDROPPER_GREY, "ss-drop-grey", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="currentColor" opacity="0.42"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#);
icon!(EYEDROPPER_WHITE, "ss-drop-white", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#);
// Sheet frame with inner image bounds outline (for toggling PDF raster bounds overlay).
icon!(BOUNDS, "ss-bounds", r#"<rect x="2" y="1.5" width="12" height="13" rx="1.2" stroke="currentColor" opacity="0.45" fill="none"/><rect x="4.5" y="4" width="7" height="8" rx="0.6" stroke="currentColor" stroke-width="1.3" fill="none"/>"#);
