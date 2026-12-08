use super::transcript_reveal_offset;

#[test]
fn reveal_offset_keeps_selected_anchor_visible() {
    assert_eq!(transcript_reveal_offset(0, 10, 20), 0);
    assert_eq!(transcript_reveal_offset(15, 10, 20), 12);
    let clamped = transcript_reveal_offset(30, 10, 20);
    assert_eq!(clamped, 20);
    assert!(clamped <= 20, "offset never exceeds the rendered maximum");
    for anchor in [0, 5, 12, 18] {
        let offset = transcript_reveal_offset(anchor, 10, 20);
        assert!(anchor >= offset && anchor < offset + 10, "anchor {anchor} is in view");
    }
}
