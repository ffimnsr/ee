//! Terminal MCP tool validation and dispatch extracted from `dispatch.rs`.

use super::*;
use serde_json::json;

impl EeMcpProxy {
    /// Dispatches one terminal proxy tool call, returning `None` for non-terminal names.
    pub(super) async fn dispatch_terminal_tool(
        &self,
        request: &CallToolRequestParams,
    ) -> Option<Result<CallToolResponse, ErrorData>> {
        if !matches!(
            request.name.as_ref(),
            "ee_terminal_create"
                | "ee_terminal_output"
                | "ee_terminal_output_since"
                | "ee_terminal_wait"
                | "ee_terminal_wait_long"
                | "ee_terminal_kill"
                | "ee_terminal_release"
                | "ee_terminal_open"
                | "ee_terminal_list"
                | "ee_terminal_input"
                | "ee_terminal_resize"
                | "ee_terminal_screen"
                | "ee_terminal_wait_activity"
        ) {
            return None;
        }
        Some(self.dispatch_terminal_tool_checked(request).await)
    }

    async fn dispatch_terminal_tool_checked(
        &self,
        request: &CallToolRequestParams,
    ) -> Result<CallToolResponse, ErrorData> {
        match request.name.as_ref() {
            "ee_terminal_create" => {
                let arguments = require_arguments(request)?;
                let command = require_string(arguments, "command")?;
                if command.is_empty() {
                    return Err(ErrorData::invalid_params(
                        "argument 'command' must not be empty",
                        None,
                    ));
                }
                let args = string_array(arguments, "args")?;
                let cwd = match optional_string(arguments, "cwd")? {
                    Some(cwd) => {
                        require_absolute(&cwd)?;
                        Some(cwd)
                    }
                    None => None,
                };
                let env = env_pairs(arguments)?;
                Ok(self
                    .backend
                    .terminal_create(command.to_owned(), args, cwd, env)
                    .await
                    .map(|id| complete(CallToolResult::success(vec![ContentBlock::text(id)])))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_output" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                Ok(self
                    .backend
                    .terminal_output(terminal_id.to_owned())
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_output_since" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                let since_seq =
                    u64::from(optional_u32(arguments, "since_seq")?.ok_or_else(|| {
                        ErrorData::invalid_params("missing required argument 'since_seq'", None)
                    })?);
                Ok(self
                    .backend
                    .terminal_output_since(terminal_id.to_owned(), since_seq)
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_wait" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                Ok(self
                    .backend
                    .terminal_wait(terminal_id.to_owned())
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_wait_long" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                let timeout_ms = u64::from(require_positive_u32(arguments, "timeout_ms")?);
                Ok(self
                    .backend
                    .terminal_wait_long(terminal_id.to_owned(), timeout_ms)
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_kill" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                Ok(self
                    .backend
                    .terminal_kill(terminal_id.to_owned())
                    .await
                    .map(|()| {
                        complete(CallToolResult::structured(json!({ "terminalId": terminal_id })))
                    })
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_release" => {
                let arguments = require_arguments(request)?;
                let terminal_id = require_nonempty_string(arguments, "terminal_id")?;
                Ok(self
                    .backend
                    .terminal_release(terminal_id.to_owned())
                    .await
                    .map(|()| {
                        complete(CallToolResult::structured(json!({ "terminalId": terminal_id })))
                    })
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_open" => {
                let arguments = optional_arguments(request)?;
                require_exact_argument_keys(
                    &arguments,
                    &["command", "args", "cwd", "env", "cols", "rows", "name"],
                )?;
                let command = match optional_nonempty_string(&arguments, "command")? {
                    Some(command) if command.trim().is_empty() => {
                        return Err(ErrorData::invalid_params(
                            "argument 'command' must not be blank",
                            None,
                        ));
                    }
                    command => command,
                };
                let args = string_array(&arguments, "args")?;
                let cwd = match optional_string(&arguments, "cwd")? {
                    Some(cwd) => {
                        require_absolute(&cwd)?;
                        Some(cwd)
                    }
                    None => None,
                };
                let env = env_pairs(&arguments)?;
                let cols =
                    optional_u16_range(&arguments, "cols", MIN_TERMINAL_COLS, MAX_TERMINAL_COLS)?;
                let rows =
                    optional_u16_range(&arguments, "rows", MIN_TERMINAL_ROWS, MAX_TERMINAL_ROWS)?;
                let name = match optional_nonempty_string(&arguments, "name")? {
                    Some(name) if name.len() > MAX_TERMINAL_NAME_BYTES => {
                        return Err(ErrorData::invalid_params(
                            format!("argument 'name' exceeds {MAX_TERMINAL_NAME_BYTES} byte cap"),
                            None,
                        ));
                    }
                    name => name,
                };
                let params = TerminalOpenParams { command, args, cwd, env, cols, rows, name };
                Ok(self
                    .backend
                    .terminal_open(params)
                    .await
                    .map(|id| complete(CallToolResult::success(vec![ContentBlock::text(id)])))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_list" => {
                require_no_arguments(request)?;
                Ok(self
                    .backend
                    .terminal_list()
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_input" => {
                let arguments = require_arguments(request)?;
                require_exact_argument_keys(arguments, &["terminal_id", "input"])?;
                let terminal_id = require_terminal_id(arguments)?;
                let input = require_string(arguments, "input")?;
                if input.len() > MAX_TERMINAL_INPUT_BYTES {
                    return Err(ErrorData::invalid_params(
                        format!("argument 'input' exceeds {MAX_TERMINAL_INPUT_BYTES} byte cap"),
                        None,
                    ));
                }
                Ok(self
                    .backend
                    .terminal_input(terminal_id.to_owned(), input.to_owned())
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_resize" => {
                let arguments = require_arguments(request)?;
                require_exact_argument_keys(arguments, &["terminal_id", "cols", "rows"])?;
                let terminal_id = require_terminal_id(arguments)?;
                let cols =
                    require_u16_range(arguments, "cols", MIN_TERMINAL_COLS, MAX_TERMINAL_COLS)?;
                let rows =
                    require_u16_range(arguments, "rows", MIN_TERMINAL_ROWS, MAX_TERMINAL_ROWS)?;
                Ok(self
                    .backend
                    .terminal_resize(terminal_id.to_owned(), cols, rows)
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_screen" => {
                let arguments = require_arguments(request)?;
                require_exact_argument_keys(arguments, &["terminal_id"])?;
                let terminal_id = require_terminal_id(arguments)?;
                Ok(self
                    .backend
                    .terminal_screen(terminal_id.to_owned())
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            "ee_terminal_wait_activity" => {
                let arguments = require_arguments(request)?;
                require_exact_argument_keys(
                    arguments,
                    &["terminal_id", "timeout_ms", "after_seq", "after_revision"],
                )?;
                let terminal_id = require_terminal_id(arguments)?;
                let timeout_ms = match optional_u32(arguments, "timeout_ms")? {
                    Some(value) if (1..=MAX_TERMINAL_WAIT_ACTIVITY_MS as u32).contains(&value) => {
                        u64::from(value)
                    }
                    Some(_) => {
                        return Err(ErrorData::invalid_params(
                            format!(
                                "argument 'timeout_ms' must be between 1 and {MAX_TERMINAL_WAIT_ACTIVITY_MS}"
                            ),
                            None,
                        ));
                    }
                    None => DEFAULT_TERMINAL_WAIT_ACTIVITY_MS,
                };
                let after_seq = optional_nonnegative_u64(arguments, "after_seq")?;
                let after_revision = optional_nonnegative_u64(arguments, "after_revision")?;
                Ok(self
                    .backend
                    .terminal_wait_activity(
                        terminal_id.to_owned(),
                        timeout_ms,
                        after_seq,
                        after_revision,
                    )
                    .await
                    .map(|result| complete(CallToolResult::structured(json!(result))))
                    .unwrap_or_else(backend_error_result))
            }
            _ => Err(ErrorData::method_not_found::<rmcp::model::CallToolRequestMethod>()),
        }
    }
}

fn optional_arguments(request: &CallToolRequestParams) -> Result<JsonObject, ErrorData> {
    match request.arguments.as_ref() {
        Some(arguments) => Ok(arguments.clone()),
        None => Ok(JsonObject::new()),
    }
}

fn require_terminal_id(arguments: &JsonObject) -> Result<&str, ErrorData> {
    require_bounded_nonempty_string(arguments, "terminal_id", MAX_TERMINAL_ID_BYTES)
}

fn optional_nonnegative_u64(arguments: &JsonObject, key: &str) -> Result<Option<u64>, ErrorData> {
    let Some(value) = arguments.get(key) else {
        return Ok(None);
    };
    value.as_u64().map(Some).ok_or_else(|| {
        ErrorData::invalid_params(format!("argument '{key}' must be a non-negative integer"), None)
    })
}

fn optional_u16_range(
    arguments: &JsonObject,
    key: &str,
    min: u16,
    max: u16,
) -> Result<Option<u16>, ErrorData> {
    let Some(value) = optional_u32(arguments, key)? else {
        return Ok(None);
    };
    let value = u16::try_from(value).map_err(|_| {
        ErrorData::invalid_params(format!("argument '{key}' must be between {min} and {max}"), None)
    })?;
    if !(min..=max).contains(&value) {
        return Err(ErrorData::invalid_params(
            format!("argument '{key}' must be between {min} and {max}"),
            None,
        ));
    }
    Ok(Some(value))
}

fn require_u16_range(
    arguments: &JsonObject,
    key: &str,
    min: u16,
    max: u16,
) -> Result<u16, ErrorData> {
    optional_u16_range(arguments, key, min, max)?.ok_or_else(|| {
        ErrorData::invalid_params(format!("missing required argument '{key}'"), None)
    })
}
