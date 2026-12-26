use serde_json::Value;

#[derive(Debug, Clone)]
pub enum WsClientMessage {
    Auth {
        pad_token: String,
    },
    Presence {
        name: Option<String>,
        active: Option<bool>,
        line: Option<i64>,
    },
    Patch {
        pad_id: i64,
        data: String,
        seq: Option<i64>,
        operation_id: Option<String>,
        base_version: Option<i64>,
    },
}

fn is_safe_integer(v: &Value) -> Option<i64> {
    if let Some(i) = v.as_i64() {
        Some(i)
    } else if let Some(u) = v.as_u64() {
        i64::try_from(u).ok()
    } else if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            Some(f as i64)
        } else {
            None
        }
    } else {
        None
    }
}

/// Validate an inbound JSON value against CoMark-Notepad WS client message schemas.
pub fn parse_ws_message(raw: &Value) -> Result<WsClientMessage, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "Message must be a JSON object".to_string())?;
    let msg_type = obj
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Message type must be a string".to_string())?;

    match msg_type {
        "auth" => {
            let pad_token = obj
                .get("padToken")
                .and_then(Value::as_str)
                .ok_or_else(|| "Invalid auth: padToken must be a string (1..256)".to_string())?;
            let len_u16 = pad_token.encode_utf16().count();
            if !(1..=256).contains(&len_u16) {
                return Err("Invalid auth: padToken must be a string (1..256)".to_string());
            }
            Ok(WsClientMessage::Auth {
                pad_token: pad_token.to_string(),
            })
        }
        "presence" => {
            let name = match obj.get("name") {
                None => None,
                Some(v) => {
                    let s = v.as_str().ok_or_else(|| {
                        "Invalid presence: name must be a string (<=40)".to_string()
                    })?;
                    if s.encode_utf16().count() > 40 {
                        return Err("Invalid presence: name must be a string (<=40)".to_string());
                    }
                    Some(s.to_string())
                }
            };
            let active = match obj.get("active") {
                None => None,
                Some(v) => Some(
                    v.as_bool()
                        .ok_or_else(|| "Invalid presence: active must be a boolean".to_string())?,
                ),
            };
            let line = match obj.get("line") {
                None => None,
                Some(v) => {
                    let n = is_safe_integer(v).ok_or_else(|| {
                        "Invalid presence: line must be an integer (1..100000)".to_string()
                    })?;
                    if !(1..=100_000).contains(&n) {
                        return Err(
                            "Invalid presence: line must be an integer (1..100000)".to_string()
                        );
                    }
                    Some(n)
                }
            };
            Ok(WsClientMessage::Presence { name, active, line })
        }
        "patch" => {
            let pad_id = obj
                .get("padId")
                .and_then(is_safe_integer)
                .filter(|&n| n > 0)
                .ok_or_else(|| "Invalid patch: padId must be a positive integer".to_string())?;
            let data = obj
                .get("data")
                .and_then(Value::as_str)
                .filter(|s| s.encode_utf16().count() <= 200_000)
                .ok_or_else(|| "Invalid patch: data must be a string (<=200000)".to_string())?;
            let seq = match obj.get("seq") {
                None => None,
                Some(v) => Some(
                    is_safe_integer(v)
                        .ok_or_else(|| "Invalid patch: seq must be an integer".to_string())?,
                ),
            };
            let operation_id = match obj.get("operationId") {
                None => None,
                Some(v) => {
                    let s = v.as_str().ok_or_else(|| {
                        "Invalid patch: operationId must be a string (<=128)".to_string()
                    })?;
                    if s.encode_utf16().count() > 128 {
                        return Err(
                            "Invalid patch: operationId must be a string (<=128)".to_string()
                        );
                    }
                    Some(s.to_string())
                }
            };
            let base_version = match obj.get("baseVersion") {
                None => None,
                Some(v) => {
                    let n = is_safe_integer(v).filter(|&x| x >= 0).ok_or_else(|| {
                        "Invalid patch: baseVersion must be a non-negative integer".to_string()
                    })?;
                    Some(n)
                }
            };
            Ok(WsClientMessage::Patch {
                pad_id,
                data: data.to_string(),
                seq,
                operation_id,
                base_version,
            })
        }
        _ => Err("Unknown message type".to_string()),
    }
}
