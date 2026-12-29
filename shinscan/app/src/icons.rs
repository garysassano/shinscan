//! Icons rune-kit doesn't have, drawn on its 16-unit grid with the same 1-unit stroke.

use rune::Icon;

macro_rules! icon {
    ($name:ident, $id:literal, $($body:literal),+) => {
        pub static $name: Icon = Icon { name: $id, view: 16.0, body: concat!($($body),+) };
    };
}

icon!(SUN, "ss-sun", r#"<circle cx="8" cy="8" r="3" stroke="currentColor" fill="none"/><path d="M8 1V2.5M8 13.5V15M1 8H2.5M13.5 8H15M3 3L4 4M12 12L13 13M3 13L4 12M12 4L13 3" stroke="currentColor" stroke-linecap="round"/>"#);
icon!(RIGHT, "ss-right", r#"<path d="M2.5 8H13.5M9 3.5L13.5 8L9 12.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

// Two clockwise arcs and arrowheads, distinct from the single-arrow page turns.
icon!(REFRESH, "ss-refresh", r#"<path d="M14 2.5V6H10.5M14 6A6.2 6.2 0 0 0 2.2 6M2 13.5V10H5.5M2 10A6.2 6.2 0 0 0 13.8 10" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#);

// A brush: handle, ferrule and a bristle tip.
icon!(BRUSH, "ss-brush", r#"<path d="M14.5 1.5L8 8M9.5 9.5L6.5 6.5M6.5 6.5C4.5 6.5 3.5 7.5 3.5 9.5C3.5 11.5 2.5 12.5 1.5 13.5C3.5 14.5 7.5 14.5 8.5 12.5C9.2 11.2 9.5 10.5 9.5 9.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

// A plaster lying across, with its pad: heals a spot.
icon!(BANDAGE, "ss-bandage", r#"<g transform="rotate(-45 8 8)"><rect x="0.8" y="4.8" width="14.4" height="6.4" rx="3.2" stroke="currentColor" fill="none"/><path d="M5 4.8V11.2M11 4.8V11.2" stroke="currentColor"/><g fill="currentColor"><circle cx="7" cy="7" r="0.65"/><circle cx="9" cy="7" r="0.65"/><circle cx="7" cy="9" r="0.65"/><circle cx="9" cy="9" r="0.65"/></g></g>"#);

icon!(ERASER, "ss-eraser", r#"<path d="M1.5 10L10 1.5L14.5 6L6.5 14H5.5ZM5 6.5L9.5 11M6 14H14.5" stroke="currentColor" stroke-linejoin="round" fill="none"/>"#);
icon!(CORNERS, "ss-four", r#"<path d="M4 3L12 3L14 13H2Z" stroke="currentColor" fill="none"/><g fill="currentColor"><circle cx="4" cy="3" r="1.6"/><circle cx="12" cy="3" r="1.6"/><circle cx="14" cy="13" r="1.6"/><circle cx="2" cy="13" r="1.6"/></g>"#);

// A page with a blacked-out line.
icon!(REDACT, "ss-redact", r#"<path d="M3.5 1.5H10L12.5 4V14.5H3.5Z" stroke="currentColor" stroke-linejoin="round" fill="none"/><rect x="5" y="7" width="6" height="2.5" fill="currentColor"/><path d="M5.5 11.5H10.5M5.5 4.5H8" stroke="currentColor" stroke-linecap="round"/>"#);

// Two crossing corner brackets.
icon!(CROP, "ss-crop", r#"<path d="M4 1.5V12H14.5M1.5 4H12V14.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

// A quarter-circle arrow turning left / right.
icon!(ROTATE_RIGHT, "ss-rotate-right", r#"<path d="M10.5 4.5H13.5V1.5" "#, r#"stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M13.2 4.3A6 6 0 1 0 14 8.5" stroke="currentColor" stroke-linecap="round" fill="none"/>"#);
icon!(TRASH, "ss-trash", r#"<path d="M2.5 4.5H13.5M6 4.5V2.5H10V4.5M4 4.5L4.7 13.5H11.3L12 4.5M6.8 7V11M9.2 7V11" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(COMPARE, "ss-compare", r#"<rect x="2" y="2.5" width="12" height="11" rx="1" stroke="currentColor" fill="none"/><path d="M8 1V15" stroke="currentColor" stroke-linecap="round"/><path d="M8 2.5H13C13.6 2.5 14 2.9 14 3.5V12.5C14 13.1 13.6 13.5 13 13.5H8Z" fill="currentColor" opacity="0.35"/>"#);
// The page as it was, and as it is now.
icon!(BEFORE, "ss-before", r#"<path d="M2.6 6.2A5.7 5.7 0 1 1 2.3 8.6M2.2 2.8V6.3H5.7M8 5V8.2L10.2 9.6" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(AFTER, "ss-after", r#"<path d="M8 1.8L9.6 6.4L14.2 8L9.6 9.6L8 14.2L6.4 9.6L1.8 8L6.4 6.4Z" stroke="currentColor" stroke-linejoin="round" fill="none"/>"#);
// The grip of the divider between before and after.
icon!(DIVIDER, "ss-divider", r#"<path d="M5.5 4.5L2 8L5.5 11.5M10.5 4.5L14 8L10.5 11.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(SCAN, "ss-scan", r#"<path d="M2 5V3C2 2.4 2.4 2 3 2H5M11 2H13C13.6 2 14 2.4 14 3V5M14 11V13C14 13.6 13.6 14 13 14H11M5 14H3C2.4 14 2 13.6 2 13V11M2 8H14" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(EXPORT, "ss-export", r#"<path d="M8 10V1.5M5 4.5L8 1.5L11 4.5M3.5 7.5H2.5V14.5H13.5V7.5H12.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);

// Photoshop-style black / grey / white point eyedropper pipettes:
// solid bulb + collar + diagonal glass tube tapering to bottom-left tip, with barrel fill indicating tone.
icon!(EYEDROPPER_BLACK, "ss-drop-black", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="currentColor" stroke="currentColor" stroke-linejoin="round"/>"#);
icon!(EYEDROPPER_GREY, "ss-drop-grey", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="currentColor" opacity="0.42"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#);
icon!(EYEDROPPER_WHITE, "ss-drop-white", r#"<path d="M13.8 2.2a1.7 1.7 0 0 1 0 2.4L11.7 6.7l.8.8-1 1-4-4 1-1 .8.8 2.1-2.1a1.7 1.7 0 0 1 2.4 0Z" fill="currentColor"/><path d="M8.5 5.5l2 2-5.3 5.3-2.5.7.7-2.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#);
// Sheet frame with inner image bounds outline (for toggling PDF raster bounds overlay).
icon!(BOUNDS, "ss-bounds", r#"<rect x="2" y="1.5" width="12" height="13" rx="1.2" stroke="currentColor" opacity="0.45" fill="none"/><rect x="4.5" y="4" width="7" height="8" rx="0.6" stroke="currentColor" stroke-width="1.3" fill="none"/>"#);

// Two sliders: the app's settings.
icon!(SLIDERS, "ss-sliders", r#"<path d="M1.5 5H8.5M12.5 5H14.5M1.5 11H3.5M7.5 11H14.5" stroke="currentColor" stroke-linecap="round"/><circle cx="10.5" cy="5" r="2" stroke="currentColor" fill="none"/><circle cx="5.5" cy="11" r="2" stroke="currentColor" fill="none"/>"#);
// A page with lines of text: what the page is.
icon!(DOCUMENT, "ss-document", r#"<path d="M3 2.5C3 1.9 3.4 1.5 4 1.5H9.5L13 5V13.5C13 14.1 12.6 14.5 12 14.5H4C3.4 14.5 3 14.1 3 13.5Z" stroke="currentColor" stroke-linejoin="round" fill="none"/><path d="M5.5 7.5H10.5M5.5 9.8H10.5M5.5 12.1H8.5" stroke="currentColor" stroke-linecap="round"/>"#);
// An item placed on its sheet.
icon!(SHEET, "ss-sheet", r#"<rect x="2.5" y="1.5" width="11" height="13" rx="1.2" stroke="currentColor" fill="none"/><rect x="5" y="4" width="6" height="4" rx="0.6" stroke="currentColor" fill="none"/>"#);
// Undo / Redo U-turn arrows (16-unit grid, 1-unit stroke; distinct from page-turn arrows).
icon!(UNDO, "ss-undo", r#"<path d="M6 3L3 6L6 9" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M3 6H9.5A3.5 3.5 0 0 1 9.5 13H5.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
icon!(REDO, "ss-redo", r#"<path d="M10 3L13 6L10 9" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/><path d="M13 6H6.5A3.5 3.5 0 0 0 6.5 13H10.5" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
// A desktop printer with a sheet emerging from the front tray.
icon!(PRINT, "ss-print", r#"<path d="M4.5 5.5V2.2H11.5V5.5" stroke="currentColor" stroke-linejoin="round" fill="none"/><path d="M4.5 11.5H2.8C2.1 11.5 1.5 10.9 1.5 10.2V6.8C1.5 6.1 2.1 5.5 2.8 5.5H13.2C13.9 5.5 14.5 6.1 14.5 6.8V10.2C14.5 10.9 13.9 11.5 13.2 11.5H11.5" stroke="currentColor" stroke-linejoin="round" fill="none"/><rect x="4.5" y="9" width="7" height="4.8" rx="0.6" stroke="currentColor" fill="none"/>"#);
// I-beam text cursor over lines: select & copy OCR text on the page.
icon!(TEXT_SELECT, "ss-text-select", r#"<path d="M5 2.5H8M8 2.5H11M8 2.5V13.5M5 13.5H8M8 13.5H11M2 6H5.5M10.5 6H14M2 10H5.5M10.5 10H14" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#);
