use crate::catalog::manifest::{ArgSpec, CommandSpec};
use crate::error::WebCliError;
use serde_json::{Map, Number, Value};

/// Maximum JS safe integer (`Number.MAX_SAFE_INTEGER = 2^53 - 1`).
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
/// Minimum JS safe integer (`Number.MIN_SAFE_INTEGER = -(2^53 - 1)`).
pub const MIN_SAFE_INTEGER: i64 = -9_007_199_254_740_991;

/// Coerces and validates raw JSON arguments against a `CommandSpec`.
///
/// Accepted top-level shapes:
/// - `Value::Null` -> treated as `{}`
/// - `Value::Object(map)` -> named args (supports canonical name and single-letter `short` aliases)
/// - `Value::Array(items)` -> bound in order to `positional: true` args
pub fn coerce_and_validate_args(
    spec: &CommandSpec,
    raw: Value,
) -> Result<Map<String, Value>, WebCliError> {
    let mut input: Map<String, Value> = match raw {
        Value::Null => Map::new(),
        Value::Object(map) => map,
        Value::Array(items) => {
            let positionals: Vec<&ArgSpec> =
                spec.args.iter().filter(|a| a.positional).collect();
            if items.len() > positionals.len() {
                return Err(WebCliError::Argument(format!(
                    "too many positional arguments for {}/{}: expected at most {}, got {}",
                    spec.site,
                    spec.name,
                    positionals.len(),
                    items.len()
                )));
            }
            let mut map = Map::new();
            for (arg, val) in positionals.into_iter().zip(items) {
                map.insert(arg.name.clone(), val);
            }
            map
        }
        other => {
            return Err(WebCliError::Argument(format!(
                "arguments for {}/{} must be an object, array, or null (got {})",
                spec.site,
                spec.name,
                json_type_name(&other)
            )));
        }
    };

    let mut out = Map::new();

    // Map declared args (canonical name or short alias)
    for arg in &spec.args {
        let raw_val = if let Some(v) = input.remove(&arg.name) {
            if let Some(ref short) = arg.short {
                input.remove(short);
            }
            Some(v)
        } else if let Some(ref short) = arg.short {
            input.remove(short)
        } else {
            None
        };

        let val_opt = match raw_val {
            Some(Value::Null) | None => None,
            Some(v) => Some(v),
        };

        if let Some(val) = val_opt {
            if arg.required && matches!(&val, Value::String(s) if s.is_empty()) {
                return Err(WebCliError::Argument(format!(
                    "missing required argument '{}' for {}/{}",
                    arg.name, spec.site, spec.name
                )));
            }
            let coerced = coerce_value(spec, arg, val)?;
            validate_choices(spec, arg, &coerced)?;
            out.insert(arg.name.clone(), coerced);
        } else if let Some(ref default_val) = arg.default {
            out.insert(arg.name.clone(), default_val.clone());
        } else if arg.required {
            return Err(WebCliError::Argument(format!(
                "missing required argument '{}' for {}/{}",
                arg.name, spec.site, spec.name
            )));
        }
    }

    // Preserve any extra caller-provided keys (e.g. facade extra kwargs)
    for (k, v) in input {
        if !out.contains_key(&k) {
            out.insert(k, v);
        }
    }

    Ok(out)
}

fn coerce_value(spec: &CommandSpec, arg: &ArgSpec, val: Value) -> Result<Value, WebCliError> {
    let ty = arg.arg_type.as_deref().unwrap_or("string");
    match ty {
        "int" | "integer" => coerce_int(spec, arg, val),
        "number" | "float" => coerce_float(spec, arg, val),
        "boolean" | "bool" => coerce_bool(spec, arg, val),
        "str" | "string" => coerce_string(spec, arg, val),
        _ => Ok(val),
    }
}

fn coerce_int(spec: &CommandSpec, arg: &ArgSpec, val: Value) -> Result<Value, WebCliError> {
    let n: i64 = match val {
        Value::Number(num) => {
            if let Some(i) = num.as_i64() {
                i
            } else if let Some(u) = num.as_u64() {
                i64::try_from(u).map_err(|_| {
                    WebCliError::Argument(format!(
                        "argument '{}' for {}/{} exceeds safe integer range",
                        arg.name, spec.site, spec.name
                    ))
                })?
            } else if let Some(f) = num.as_f64() {
                if !f.is_finite() || f.fract() != 0.0 {
                    return Err(WebCliError::Argument(format!(
                        "argument '{}' for {}/{} must be an integer",
                        arg.name, spec.site, spec.name
                    )));
                }
                if f < MIN_SAFE_INTEGER as f64 || f > MAX_SAFE_INTEGER as f64 {
                    return Err(WebCliError::Argument(format!(
                        "argument '{}' for {}/{} exceeds safe integer range",
                        arg.name, spec.site, spec.name
                    )));
                }
                f as i64
            } else {
                return Err(WebCliError::Argument(format!(
                    "argument '{}' for {}/{} must be an integer",
                    arg.name, spec.site, spec.name
                )));
            }
        }
        Value::String(s) => s.trim().parse::<i64>().map_err(|_| {
            WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be an integer (got {:?})",
                arg.name, spec.site, spec.name, s
            ))
        })?,
        other => {
            return Err(WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be an integer (got {})",
                arg.name,
                spec.site,
                spec.name,
                json_type_name(&other)
            )));
        }
    };

    if !(MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&n) {
        return Err(WebCliError::Argument(format!(
            "argument '{}' for {}/{} ({}) is outside JS safe integer range",
            arg.name, spec.site, spec.name, n
        )));
    }
    Ok(Value::Number(Number::from(n)))
}

fn coerce_float(spec: &CommandSpec, arg: &ArgSpec, val: Value) -> Result<Value, WebCliError> {
    let f: f64 = match val {
        Value::Number(num) => num.as_f64().ok_or_else(|| {
            WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be a finite number",
                arg.name, spec.site, spec.name
            ))
        })?,
        Value::String(s) => s.trim().parse::<f64>().map_err(|_| {
            WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be a number (got {:?})",
                arg.name, spec.site, spec.name, s
            ))
        })?,
        other => {
            return Err(WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be a number (got {})",
                arg.name,
                spec.site,
                spec.name,
                json_type_name(&other)
            )));
        }
    };
    if !f.is_finite() {
        return Err(WebCliError::Argument(format!(
            "argument '{}' for {}/{} must be a finite number",
            arg.name, spec.site, spec.name
        )));
    }
    Number::from_f64(f).map(Value::Number).ok_or_else(|| {
        WebCliError::Argument(format!(
            "argument '{}' for {}/{} must be a finite number",
            arg.name, spec.site, spec.name
        ))
    })
}

fn coerce_bool(spec: &CommandSpec, arg: &ArgSpec, val: Value) -> Result<Value, WebCliError> {
    match val {
        Value::Bool(b) => Ok(Value::Bool(b)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Ok(Value::Bool(true)),
            "false" | "0" => Ok(Value::Bool(false)),
            _ => Err(WebCliError::Argument(format!(
                "argument '{}' for {}/{} must be a boolean (got {:?})",
                arg.name, spec.site, spec.name, s
            ))),
        },
        other => Err(WebCliError::Argument(format!(
            "argument '{}' for {}/{} must be a boolean (got {})",
            arg.name,
            spec.site,
            spec.name,
            json_type_name(&other)
        ))),
    }
}

fn coerce_string(spec: &CommandSpec, arg: &ArgSpec, val: Value) -> Result<Value, WebCliError> {
    match val {
        Value::String(s) => Ok(Value::String(s)),
        Value::Number(n) => Ok(Value::String(n.to_string())),
        Value::Bool(b) => Ok(Value::String(b.to_string())),
        other => Err(WebCliError::Argument(format!(
            "argument '{}' for {}/{} must be a string (got {})",
            arg.name,
            spec.site,
            spec.name,
            json_type_name(&other)
        ))),
    }
}

fn validate_choices(spec: &CommandSpec, arg: &ArgSpec, val: &Value) -> Result<(), WebCliError> {
    let Some(ref choices) = arg.choices else {
        return Ok(());
    };
    if choices.is_empty() {
        return Ok(());
    }
    let as_str = match val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => val.to_string(),
    };
    if !choices.iter().any(|c| c == &as_str) {
        return Err(WebCliError::Argument(format!(
            "invalid value {:?} for argument '{}' of {}/{}; allowed choices: {}",
            as_str,
            arg.name,
            spec.site,
            spec.name,
            choices.join(", ")
        )));
    }
    Ok(())
}

fn json_type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::manifest::CommandAccess;
    use crate::config::AdapterOrigin;
    use serde_json::json;

    fn sample_spec() -> CommandSpec {
        CommandSpec {
            site: "demo".to_string(),
            name: "search".to_string(),
            aliases: vec![],
            description: "demo search".to_string(),
            access: CommandAccess::Read,
            example: None,
            domain: None,
            strategy: "public".to_string(),
            browser: false,
            args: vec![
                ArgSpec {
                    name: "query".to_string(),
                    short: None,
                    arg_type: Some("string".to_string()),
                    default: None,
                    required: true,
                    value_required: false,
                    positional: true,
                    help: None,
                    choices: None,
                },
                ArgSpec {
                    name: "limit".to_string(),
                    short: Some("l".to_string()),
                    arg_type: Some("int".to_string()),
                    default: Some(json!(20)),
                    required: false,
                    value_required: false,
                    positional: false,
                    help: None,
                    choices: None,
                },
                ArgSpec {
                    name: "sort".to_string(),
                    short: Some("s".to_string()),
                    arg_type: Some("string".to_string()),
                    default: Some(json!("hot")),
                    required: false,
                    value_required: false,
                    positional: false,
                    help: None,
                    choices: Some(vec!["hot".to_string(), "new".to_string()]),
                },
            ],
            columns: None,
            pipeline: None,
            default_format: None,
            module_path: "demo/search.js".to_string(),
            source_file: None,
            navigate_before: None,
            site_session: None,
            default_window_mode: None,
            origin: AdapterOrigin::Embedded,
        }
    }

    #[test]
    fn null_populates_defaults_and_rejects_missing_required() {
        let mut spec = sample_spec();
        assert!(matches!(
            coerce_and_validate_args(&spec, Value::Null),
            Err(WebCliError::Argument(_))
        ));

        spec.args[0].required = false;
        spec.args[0].default = Some(json!("rust"));
        let out = coerce_and_validate_args(&spec, Value::Null).unwrap();
        assert_eq!(out["query"], json!("rust"));
        assert_eq!(out["limit"], json!(20));
        assert_eq!(out["sort"], json!("hot"));
    }

    #[test]
    fn array_binds_positionals_in_order() {
        let spec = sample_spec();
        let out = coerce_and_validate_args(&spec, json!(["rust agent"])).unwrap();
        assert_eq!(out["query"], json!("rust agent"));
        assert_eq!(out["limit"], json!(20));

        assert!(matches!(
            coerce_and_validate_args(&spec, json!(["a", "extra"])),
            Err(WebCliError::Argument(_))
        ));
    }

    #[test]
    fn short_aliases_coercion_choices_and_safe_int_bounds() {
        let spec = sample_spec();
        let out =
            coerce_and_validate_args(&spec, json!({ "query": "ai", "l": "15", "s": "new" }))
                .unwrap();
        assert_eq!(out["limit"], json!(15));
        assert_eq!(out["sort"], json!("new"));
        assert!(!out.contains_key("l"));

        // Invalid choice
        assert!(matches!(
            coerce_and_validate_args(&spec, json!({ "query": "ai", "sort": "invalid" })),
            Err(WebCliError::Argument(_))
        ));

        // Exceeds JS safe integer
        assert!(matches!(
            coerce_and_validate_args(
                &spec,
                json!({ "query": "ai", "limit": MAX_SAFE_INTEGER + 1 })
            ),
            Err(WebCliError::Argument(_))
        ));
    }

    #[test]
    fn str_type_coerces_scalars_rejects_aggregates_and_empty_required() {
        let mut spec = sample_spec();
        spec.args[0].arg_type = Some("str".to_string());

        // "str" coerces integer and boolean to string
        let out_int = coerce_and_validate_args(&spec, json!({ "query": 42 })).unwrap();
        assert_eq!(out_int["query"], json!("42"));

        let out_bool = coerce_and_validate_args(&spec, json!({ "query": true })).unwrap();
        assert_eq!(out_bool["query"], json!("true"));

        // "str" rejects object and array
        assert!(matches!(
            coerce_and_validate_args(&spec, json!({ "query": { "nested": 1 } })),
            Err(WebCliError::Argument(_))
        ));
        assert!(matches!(
            coerce_and_validate_args(&spec, json!({ "query": ["a", "b"] })),
            Err(WebCliError::Argument(_))
        ));

        // required: true rejects empty string ""
        assert!(matches!(
            coerce_and_validate_args(&spec, json!({ "query": "" })),
            Err(WebCliError::Argument(_))
        ));
        assert!(matches!(
            coerce_and_validate_args(&spec, json!([""])),
            Err(WebCliError::Argument(_))
        ));
    }
}
