//! ACP v1 ↔ v2 elicitation translation.
//!
//! Both protocol generations define `elicitation/create` with the same core
//! payload, but the SDK models them as distinct schema types.  The v2 schema
//! also adds forward-compatible extension points (unknown string formats,
//! unknown property types).  These helpers keep translation at the protocol
//! boundary, using the official SDK types and applying the v2 form rules:
//!
//! - an unknown string `format` is treated as plain text (the keyword is
//!   dropped so the v1 UI renders an ordinary string field);
//! - an optional property with an unknown schema type is omitted, while a
//!   required one rejects the whole request with `Invalid params`;
//! - a required entry without a matching property and a property that sets
//!   both `enum` and `oneOf` reject the request with `Invalid params`.

use serde_json::Value;

use crate::{CreateElicitationRequest, CreateElicitationResponse, v2};

/// Converts a v1 elicitation/complete notification id to the v2 id type.
#[must_use]
pub fn elicitation_id_to_v2(id: &crate::ElicitationId) -> v2::ElicitationId {
    v2::ElicitationId::new(id.0.to_string())
}

/// Converts a v2 elicitation/complete notification id to the v1 id type.
#[must_use]
pub fn elicitation_id_from_v2(id: &v2::ElicitationId) -> crate::ElicitationId {
    crate::ElicitationId::new(id.0.to_string())
}

/// Converts a typed v1 request into its v2 schema type.
///
/// Fails closed for custom/unknown modes that this client never renders.
pub fn elicitation_request_to_v2(
    request: CreateElicitationRequest,
) -> Result<v2::CreateElicitationRequest, String> {
    if !matches!(request.mode, crate::ElicitationMode::Form(_) | crate::ElicitationMode::Url(_)) {
        return Err(String::from("unsupported elicitation mode"));
    }
    let value = serde_json::to_value(&request).map_err(|error| error.to_string())?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Converts a typed v2 request into the v1 shape used by the host bridge.
///
/// Applies the v2 form schema rules before deserializing into the v1 type.
pub fn elicitation_request_from_v2(
    request: v2::CreateElicitationRequest,
) -> Result<CreateElicitationRequest, String> {
    match &request.mode {
        v2::ElicitationMode::Form(_) | v2::ElicitationMode::Url(_) => {}
        _ => return Err(String::from("unsupported elicitation mode")),
    }
    let mut value = serde_json::to_value(&request).map_err(|error| error.to_string())?;
    if matches!(request.mode, v2::ElicitationMode::Form(_)) {
        normalize_v2_form_schema(&mut value)?;
    }
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Converts a typed v1 response into its v2 schema type.
pub fn elicitation_response_to_v2(
    response: CreateElicitationResponse,
) -> Result<v2::CreateElicitationResponse, String> {
    let value = serde_json::to_value(&response).map_err(|error| error.to_string())?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// Converts a typed v2 response into the v1 shape returned to providers.
pub fn elicitation_response_from_v2(
    response: v2::CreateElicitationResponse,
) -> Result<CreateElicitationResponse, String> {
    let value = serde_json::to_value(&response).map_err(|error| error.to_string())?;
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn normalize_v2_form_schema(request: &mut Value) -> Result<(), String> {
    let schema = request
        .get_mut("requestedSchema")
        .ok_or_else(|| String::from("missing requestedSchema"))?;
    let schema =
        schema.as_object_mut().ok_or_else(|| String::from("requestedSchema must be an object"))?;

    let required: Vec<String> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|entries| entries.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();

    let mut remove = Vec::new();
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (name, property) in properties.iter_mut() {
            let Some(property) = property.as_object_mut() else {
                if required.contains(name) {
                    return Err(format!("required property {name:?} has an invalid schema"));
                }
                remove.push(name.clone());
                continue;
            };
            if property.get("enum").is_some_and(|value| !value.is_null())
                && property.get("oneOf").is_some_and(|value| !value.is_null())
            {
                return Err(format!("property {name:?} sets both enum and oneOf"));
            }
            for keyword in ["enum", "oneOf", "anyOf"] {
                if let Some(value) = property.get(keyword)
                    && !value.is_null()
                    && !value.as_array().is_some_and(|items| !items.is_empty())
                {
                    return Err(format!(
                        "property {name:?} {keyword} must contain at least one option"
                    ));
                }
            }
            if let Some(items) = property.get("items").and_then(Value::as_object) {
                for keyword in ["enum", "anyOf"] {
                    if let Some(value) = items.get(keyword)
                        && !value.is_null()
                        && !value.as_array().is_some_and(|options| !options.is_empty())
                    {
                        return Err(format!(
                            "property {name:?} items {keyword} must contain at least one option"
                        ));
                    }
                }
            }
            let type_name = property.get("type").and_then(Value::as_str).unwrap_or_default();
            let known_type =
                matches!(type_name, "string" | "number" | "integer" | "boolean" | "array");
            if !known_type {
                if required.contains(name) {
                    return Err(format!(
                        "required property {name:?} has an unknown type {type_name:?}"
                    ));
                }
                remove.push(name.clone());
                continue;
            }
            if type_name == "string"
                && property
                    .get("format")
                    .and_then(Value::as_str)
                    .is_some_and(|format| !matches!(format, "email" | "uri" | "date" | "date-time"))
            {
                property.remove("format");
            }
        }
        for name in remove {
            properties.remove(&name);
        }
    }

    for name in required {
        let present = schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| properties.contains_key(&name));
        if !present {
            return Err(format!("required property {name:?} has no matching property"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn v2_request(value: Value) -> v2::CreateElicitationRequest {
        serde_json::from_value(value).expect("valid v2 request fixture")
    }

    #[test]
    fn v1_form_request_roundtrips_through_v2() {
        let request = CreateElicitationRequest::new(
            crate::ElicitationMode::Form(crate::ElicitationFormMode::new(
                crate::ElicitationSessionScope::new("s1"),
                crate::ElicitationSchema::new().string("name", true),
            )),
            "your name",
        );
        let v2_request = elicitation_request_to_v2(request.clone()).expect("converts to v2");
        let roundtrip = elicitation_request_from_v2(v2_request).expect("converts back to v1");
        assert_eq!(roundtrip, request);
    }

    #[test]
    fn v2_unknown_string_format_is_treated_as_plain_text() {
        let request = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "contact": { "type": "string", "format": "future-format" }
                }
            }
        }));
        let converted = elicitation_request_from_v2(request).expect("converts");
        let crate::ElicitationMode::Form(form) = converted.mode else {
            panic!("expected form mode");
        };
        let crate::ElicitationPropertySchema::String(property) =
            form.requested_schema.properties.get("contact").expect("property")
        else {
            panic!("expected string property");
        };
        assert!(property.format.is_none(), "unknown format becomes plain text");
    }

    #[test]
    fn v2_optional_unknown_property_is_omitted_and_required_one_rejects() {
        let optional = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" },
                    "future": { "type": "future-type" }
                }
            }
        }));
        let converted = elicitation_request_from_v2(optional).expect("optional unknown omitted");
        let crate::ElicitationMode::Form(form) = converted.mode else {
            panic!("expected form mode");
        };
        assert!(form.requested_schema.properties.contains_key("name"));
        assert!(!form.requested_schema.properties.contains_key("future"));

        let required = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": { "future": { "type": "future-type" } },
                "required": ["future"]
            }
        }));
        assert!(elicitation_request_from_v2(required).unwrap_err().contains("unknown type"));
    }

    #[test]
    fn v2_invalid_required_and_mixed_select_are_rejected() {
        let missing = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["ghost"]
            }
        }));
        assert!(elicitation_request_from_v2(missing).unwrap_err().contains("no matching property"));

        let mixed = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "choice": {
                        "type": "string",
                        "enum": ["a"],
                        "oneOf": [{ "const": "a", "title": "A" }]
                    }
                }
            }
        }));
        assert!(elicitation_request_from_v2(mixed).unwrap_err().contains("both enum and oneOf"));

        let empty_enum = v2_request(json!({
            "mode": "form",
            "sessionId": "s1",
            "message": "fill",
            "requestedSchema": {
                "type": "object",
                "properties": { "choice": { "type": "string", "enum": [] } }
            }
        }));
        assert!(
            elicitation_request_from_v2(empty_enum).unwrap_err().contains("at least one option")
        );
    }

    #[test]
    fn v2_url_request_and_responses_roundtrip() {
        let url_request = v2_request(json!({
            "mode": "url",
            "sessionId": "s1",
            "elicitationId": "el-1",
            "url": "https://example.com/authorize",
            "message": "authorize"
        }));
        let v1 = elicitation_request_from_v2(url_request.clone()).expect("converts to v1");
        let back = elicitation_request_to_v2(v1).expect("converts to v2");
        assert_eq!(serde_json::to_value(back).unwrap(), serde_json::to_value(url_request).unwrap());

        for action in [
            json!({ "action": "accept", "content": { "name": "Ada" } }),
            json!({ "action": "decline" }),
            json!({ "action": "cancel" }),
        ] {
            let v2_response: v2::CreateElicitationResponse =
                serde_json::from_value(action.clone()).expect("valid v2 response");
            let v1_response =
                elicitation_response_from_v2(v2_response).expect("converts to v1 response");
            let roundtrip = elicitation_response_to_v2(v1_response).expect("converts to v2");
            assert_eq!(serde_json::to_value(roundtrip).unwrap(), action);
        }
    }

    #[test]
    fn unknown_modes_fail_closed() {
        let v2_mode = v2_request(json!({
            "mode": "future",
            "sessionId": "s1",
            "message": "fill"
        }));
        assert_eq!(
            elicitation_request_from_v2(v2_mode).unwrap_err(),
            "unsupported elicitation mode"
        );

        let v1_mode = CreateElicitationRequest::new(
            crate::ElicitationMode::Other(crate::OtherElicitationMode::new(
                "future",
                crate::ElicitationSessionScope::new("s1"),
                std::collections::BTreeMap::new(),
            )),
            "fill",
        );
        assert_eq!(elicitation_request_to_v2(v1_mode).unwrap_err(), "unsupported elicitation mode");
    }
}
