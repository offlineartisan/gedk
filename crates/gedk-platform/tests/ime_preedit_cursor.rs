//! The FFI turns each backend's raw preedit cursor into the `[start, end)` character range
//! that `PlatformEvent::ImePreedit` carries.

use gedk_platform::Testing;

#[test]
fn wayland_start_length_becomes_start_end() {
    // A 4-character preedit with clause 1..3 arrives from text-input-v3 as (1, 2).
    assert_eq!(
        Testing::ime_range_from_start_length(1, 2, 4).unwrap(),
        (1, 3)
    );
    // A bare caret has zero length.
    assert_eq!(
        Testing::ime_range_from_start_length(3, 0, 4).unwrap(),
        (3, 3)
    );
    assert_eq!(
        Testing::ime_range_from_start_length(0, 0, 0).unwrap(),
        (0, 0)
    );
}

#[test]
fn wayland_start_length_clamps_to_the_preedit() {
    assert_eq!(
        Testing::ime_range_from_start_length(2, 10, 4).unwrap(),
        (2, 4)
    );
    assert_eq!(
        Testing::ime_range_from_start_length(9, 1, 4).unwrap(),
        (4, 4)
    );
    assert_eq!(
        Testing::ime_range_from_start_length(-1, 2, 4).unwrap(),
        (0, 1)
    );
    assert_eq!(
        Testing::ime_range_from_start_length(1, -3, 4).unwrap(),
        (1, 1)
    );
    assert_eq!(
        Testing::ime_range_from_start_length(i32::MAX, i32::MAX, 4).unwrap(),
        (4, 4)
    );
}

#[test]
fn macos_utf16_bmp_offsets_are_character_indices() {
    // Every BMP character is one UTF-16 unit, so offsets pass through.
    assert_eq!(
        Testing::ime_range_from_utf16("日本語", 1, 3).unwrap(),
        (1, 3)
    );
    assert_eq!(Testing::ime_range_from_utf16("abc", 2, 2).unwrap(), (2, 2));
    assert_eq!(Testing::ime_range_from_utf16("", 0, 0).unwrap(), (0, 0));
}

#[test]
fn macos_utf16_surrogate_pairs_count_as_one_character() {
    // "a😀b😀c": UTF-16 units a=0, 😀=1..3, b=3, 😀=4..6, c=6.
    let text = "a😀b😀c";
    assert_eq!(Testing::ime_range_from_utf16(text, 3, 3).unwrap(), (2, 2));
    assert_eq!(Testing::ime_range_from_utf16(text, 1, 3).unwrap(), (1, 2));
    assert_eq!(Testing::ime_range_from_utf16(text, 4, 7).unwrap(), (3, 5));
    assert_eq!(Testing::ime_range_from_utf16(text, 7, 7).unwrap(), (5, 5));
    // An offset inside a surrogate pair snaps to the start of that character.
    assert_eq!(Testing::ime_range_from_utf16(text, 2, 5).unwrap(), (1, 3));
}

#[test]
fn macos_utf16_offsets_clamp_to_the_preedit() {
    let text = "😀😀";
    assert_eq!(Testing::ime_range_from_utf16(text, 0, 99).unwrap(), (0, 2));
    assert_eq!(Testing::ime_range_from_utf16(text, 99, 99).unwrap(), (2, 2));
    // `NSNotFound` truncates to -1 on the way through the bridge.
    assert_eq!(Testing::ime_range_from_utf16(text, -1, -1).unwrap(), (0, 0));
    assert_eq!(Testing::ime_range_from_utf16(text, 4, 2).unwrap(), (2, 2));
}
