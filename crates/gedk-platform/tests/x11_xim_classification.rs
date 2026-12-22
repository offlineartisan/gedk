#![cfg(all(target_os = "linux", feature = "x11"))]

use gedk_platform::Testing;

// Xlib Xutf8LookupString status constants:
// XBufferOverflow = -1, XLookupNone = 1, XLookupChars = 2, XLookupKeySym = 3, XLookupBoth = 4.
const X_LOOKUP_CHARS: i32 = 2;
const X_LOOKUP_BOTH: i32 = 4;

#[test]
fn x11_xim_filtered_cancellation_vs_positive_commit() {
    // 1. Filtered cancellation: preedit_start -> preedit_done (no commit), followed by an
    //    ordinary printable KeyPress (keycode=38 'a', XLookupBoth) MUST NOT classify as ImeCommit.
    let after_cancel_both = Testing::x11_xim_classify_sequence(true, true, 38, X_LOOKUP_BOTH)
        .expect("classify sequence");
    assert!(
        !after_cancel_both,
        "ordinary printable KeyPress after preedit_done must emit TextInput, not ImeCommit"
    );

    // 2. Filtered cancellation followed by keycode!=0 XLookupChars with composition already ended
    //    MUST NOT classify as ImeCommit either.
    let after_cancel_chars = Testing::x11_xim_classify_sequence(true, true, 38, X_LOOKUP_CHARS)
        .expect("classify sequence");
    assert!(
        !after_cancel_chars,
        "non-zero keycode after preedit_done must not emit ImeCommit"
    );

    // 3. Positive XIM commit via XIM protocol marker keycode == 0 (even without preedit_start).
    let zero_keycode_commit = Testing::x11_xim_classify_sequence(false, false, 0, X_LOOKUP_CHARS)
        .expect("classify sequence");
    assert!(
        zero_keycode_commit,
        "keycode == 0 XIM synthesized commit must classify as ImeCommit"
    );

    // 4. Positive XIM commit via keycode == 0 during active preedit.
    let active_zero_commit = Testing::x11_xim_classify_sequence(true, false, 0, X_LOOKUP_CHARS)
        .expect("classify sequence");
    assert!(active_zero_commit);

    // 5. Positive XIM commit via XLookupChars while composition is actively open.
    let active_chars_commit = Testing::x11_xim_classify_sequence(true, false, 38, X_LOOKUP_CHARS)
        .expect("classify sequence");
    assert!(
        active_chars_commit,
        "XLookupChars during active composition must classify as ImeCommit"
    );
}
