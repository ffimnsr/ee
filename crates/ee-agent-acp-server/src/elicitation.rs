//! Client elicitation capability tracking for the agent-side bridge.
//!
//! The agent must not request an elicitation mode the client did not
//! advertise.  ACP v1 and v2 express the same `elicitation` capability shape
//! as distinct SDK types, so initialize records the advertised modes once and
//! every `ClientBridge::create_elicitation` call is gated against them.

use ee_agent_protocol::{ElicitationCapabilities, ElicitationMode, v2};

/// Which elicitation modes the connected client advertised at `initialize`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ClientElicitationSupport {
    form: bool,
    url: bool,
}

impl ClientElicitationSupport {
    /// Reads the v1 `clientCapabilities.elicitation` shape.
    #[must_use]
    pub(crate) fn from_v1(capabilities: Option<&ElicitationCapabilities>) -> Self {
        let Some(capabilities) = capabilities else {
            return Self::default();
        };
        Self { form: capabilities.form.is_some(), url: capabilities.url.is_some() }
    }

    /// Reads the v2 `capabilities.elicitation` shape.
    #[must_use]
    pub(crate) fn from_v2(capabilities: Option<&v2::ElicitationCapabilities>) -> Self {
        let Some(capabilities) = capabilities else {
            return Self::default();
        };
        Self { form: capabilities.form.is_some(), url: capabilities.url.is_some() }
    }

    /// Whether the client advertised support for the mode of a v1 request.
    #[must_use]
    pub(crate) fn supports_v1_mode(&self, mode: &ElicitationMode) -> bool {
        match mode {
            ElicitationMode::Form(_) => self.form,
            ElicitationMode::Url(_) => self.url,
            _ => false,
        }
    }

    /// Human-readable mode label for diagnostics.
    #[must_use]
    pub(crate) fn mode_label(mode: &ElicitationMode) -> &'static str {
        match mode {
            ElicitationMode::Form(_) => "form",
            ElicitationMode::Url(_) => "url",
            _ => "unknown",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ee_agent_protocol::{
        ElicitationFormMode, ElicitationSchema, ElicitationSessionScope, ElicitationUrlMode,
    };

    #[test]
    fn v1_capabilities_map_explicit_modes() {
        assert_eq!(ClientElicitationSupport::from_v1(None), ClientElicitationSupport::default());
        assert_eq!(
            ClientElicitationSupport::from_v1(Some(&ElicitationCapabilities::new())),
            ClientElicitationSupport::default()
        );
        let form = ElicitationCapabilities::new()
            .form(ee_agent_protocol::ElicitationFormCapabilities::new());
        assert_eq!(
            ClientElicitationSupport::from_v1(Some(&form)),
            ClientElicitationSupport { form: true, url: false }
        );
        let url = ElicitationCapabilities::new()
            .url(ee_agent_protocol::ElicitationUrlCapabilities::new());
        assert_eq!(
            ClientElicitationSupport::from_v1(Some(&url)),
            ClientElicitationSupport { form: false, url: true }
        );
    }

    #[test]
    fn v2_capabilities_follow_explicit_presence_semantics() {
        let omitted: v2::ElicitationCapabilities = serde_json::from_str("{}").unwrap();
        assert!(ClientElicitationSupport::from_v2(Some(&omitted)).eq(&Default::default()));

        let form: v2::ElicitationCapabilities = serde_json::from_str(r#"{"form":{}}"#).unwrap();
        assert_eq!(
            ClientElicitationSupport::from_v2(Some(&form)),
            ClientElicitationSupport { form: true, url: false }
        );

        let url: v2::ElicitationCapabilities =
            serde_json::from_str(r#"{"form":null,"url":{}}"#).unwrap();
        assert_eq!(
            ClientElicitationSupport::from_v2(Some(&url)),
            ClientElicitationSupport { form: false, url: true }
        );
    }

    #[test]
    fn mode_support_checks_the_requested_mode_only() {
        let form = ClientElicitationSupport { form: true, url: false };
        let scope = ElicitationSessionScope::new("s1");
        let form_mode = ElicitationMode::Form(ElicitationFormMode::new(
            scope.clone(),
            ElicitationSchema::new(),
        ));
        let url_mode =
            ElicitationMode::Url(ElicitationUrlMode::new(scope, "el-1", "https://example.com"));
        assert!(form.supports_v1_mode(&form_mode));
        assert!(!form.supports_v1_mode(&url_mode));
        assert_eq!(ClientElicitationSupport::mode_label(&form_mode), "form");
        assert_eq!(ClientElicitationSupport::mode_label(&url_mode), "url");
    }
}
