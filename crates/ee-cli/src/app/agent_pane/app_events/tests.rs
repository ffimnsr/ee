use super::*;
use ee_agent_protocol::{PermissionOption, RequestPermissionOutcome, SelectedPermissionOutcome};

fn option(id: &str, kind: PermissionOptionKind) -> PermissionOption {
    PermissionOption::new(id.to_string(), id.to_string(), kind)
}

#[test]
fn auto_outcome_never_selects_allow_always_or_missing_kinds() {
    assert_eq!(
        select_permission_option(
            &[option("always", PermissionOptionKind::AllowAlways)],
            &[PermissionOptionKind::AllowOnce]
        ),
        None,
        "AllowAlways must never be auto-selected"
    );
    assert_eq!(
        select_permission_option(
            &[
                option("once", PermissionOptionKind::AllowOnce),
                option("always", PermissionOptionKind::AllowAlways),
            ],
            &[PermissionOptionKind::AllowOnce]
        ),
        Some(RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("once")))
    );
    assert_eq!(
        select_permission_option(
            &[option("reject", PermissionOptionKind::RejectOnce)],
            &[PermissionOptionKind::RejectOnce, PermissionOptionKind::RejectAlways]
        ),
        Some(RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new("reject")))
    );
}
