//! 行协议的编解码
//!
//! 一行一条 JSON，不带 `jsonrpc` 字段：
//! - 请求 `{id, method, params}`
//! - 回应 `{id, result}` 或 `{id, error:{code, message}}`
//! - 通知 `{method, params}`（没有 id）
//!
//! id 可以是数字，也可以是字符串。本模块只做纯函数的解析与编码，不碰 I/O。

use super::images::{IMAGE_TYPES, MAX_IMAGES};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// 方法不存在
pub const METHOD_NOT_FOUND: i64 = -32601;
/// 参数不对
pub const INVALID_PARAMS: i64 = -32602;
/// 运行起不来（配置或装配失败）
pub const RUN_START_FAILED: i64 = -32000;
/// 会话不存在
pub const SESSION_NOT_FOUND: i64 = -32004;

/// 写往标准输出的整行（不含换行），由写线程逐行输出
pub type Outbox = tokio::sync::mpsc::UnboundedSender<OutputLine>;

/// 所有消息共用一个 FIFO。文本增量的配额在输出完成或写端退出时自动释放。
pub struct OutputLine {
    pub text: String,
    pub permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl From<String> for OutputLine {
    fn from(text: String) -> Self {
        Self { text, permit: None }
    }
}

/// 对端回应里的错误对象
#[derive(Debug, Clone, PartialEq)]
pub struct WireError {
    pub code: i64,
    pub message: String,
}

/// 从标准输入读到的一条消息
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// 对端发来的请求，需要回应
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    /// 对端对我们所发请求的回应（例如审批结果）
    Response {
        id: Value,
        result: Option<Value>,
        error: Option<WireError>,
    },
}

/// 解析一行输入。
///
/// 不是 JSON、不是对象、没有 id 的通知、既无 result 也无 error 的，都返回 `None`
/// （调用方直接丢弃，不回应）。id 只接受数字或字符串，缺失或为 `null` 视为没有 id。
pub fn parse_line(line: &str) -> Option<Incoming> {
    let mut value: Value = serde_json::from_str(line).ok()?;
    let object = value.as_object_mut()?;

    let id = object.remove("id")?;
    if !(id.is_number() || id.is_string()) {
        return None;
    }

    // 带 method 的是请求；method 不是字符串的整条丢弃
    if let Some(method) = object.remove("method") {
        let Value::String(method) = method else {
            return None;
        };
        return Some(Incoming::Request {
            id,
            method,
            params: object.remove("params").unwrap_or(Value::Null),
        });
    }

    let result = object.remove("result");
    // `"error": null` 等同于没有 error
    let error = object
        .get("error")
        .filter(|e| !e.is_null())
        .map(|e| WireError {
            code: e.get("code").and_then(Value::as_i64).unwrap_or(0),
            message: e
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });
    if result.is_none() && error.is_none() {
        return None;
    }
    Some(Incoming::Response { id, result, error })
}

/// 成功回应（整行，不含换行）
pub fn response(id: &Value, result: Value) -> String {
    json!({ "id": id, "result": result }).to_string()
}

/// 错误回应（整行，不含换行）
pub fn error_response(id: &Value, code: i64, message: &str) -> String {
    json!({ "id": id, "error": { "code": code, "message": message } }).to_string()
}

/// 通知（整行，不含换行）
pub fn notification(method: &str, params: Value) -> String {
    json!({ "method": method, "params": params }).to_string()
}

/// 我们发给对端的请求（整行，不含换行）
pub fn request(id: u64, method: &str, params: Value) -> String {
    json!({ "id": id, "method": method, "params": params }).to_string()
}

/// 随提问带来的一张图片：本机文件的路径和发送方声明的 MIME 类型。
/// 文件在 `run/start` 时才读、才校验类型和大小，这里只是引用
#[derive(Debug, Clone, PartialEq)]
pub struct ImageRef {
    pub path: PathBuf,
    pub mime_type: String,
}

/// `run/start` 的参数
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Start,
    Resume,
    Verify,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Desktop {
    pub action: Option<Action>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunStart {
    pub desktop: Desktop,
    pub run_id: String,
    pub cwd: PathBuf,
    pub prompt: String,
    pub session_id: Option<String>,
    pub extra_roots: Vec<PathBuf>,
    /// 随提问带来的图片；没有就是空。带图片的运行改用 `vision_model`
    pub images: Vec<ImageRef>,
}

/// 取非空字符串字段
pub(super) fn non_empty_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// 绝对路径且是已存在的目录
pub(super) fn existing_absolute_dir(path: &str) -> Option<PathBuf> {
    let path = Path::new(path);
    (path.is_absolute() && path.is_dir()).then(|| path.to_path_buf())
}

/// 校验并解析 `run/start` 的参数；错误文字是英文，只在程序出错时出现
pub fn parse_run_start(params: &Value) -> Result<RunStart, String> {
    parse_action(params, Action::Start)
}

pub fn parse_action(params: &Value, action: Action) -> Result<RunStart, String> {
    let run_id = parse_run_id(params)?;
    let v2 = match params.get("protocolVersion") {
        None => false,
        Some(v) if v.as_u64() == Some(2) => true,
        _ => return Err("unsupported protocolVersion".into()),
    };
    let model = match params.get("model") {
        None => None,
        Some(v) if v2 && action != Action::Verify => Some(
            v.as_str()
                .filter(|s| baiji_app::vision::valid_model(s))
                .ok_or("invalid model")?
                .to_owned(),
        ),
        _ => return Err("model requires a protocol 2 conversation".into()),
    };

    let cwd = non_empty_str(params, "cwd")
        .and_then(existing_absolute_dir)
        .ok_or("cwd must be an existing absolute directory")?;

    let prompt = if action == Action::Start {
        non_empty_str(params, "prompt")
            .ok_or("prompt must be a non-empty string")?
            .to_string()
    } else {
        if !v2
            || non_empty_str(params, "sessionId").is_none()
            || params.get("prompt").is_some()
            || params.get("images").is_some()
        {
            return Err(
                "resume/verify requires protocolVersion 2, sessionId and no prompt or images"
                    .into(),
            );
        }
        String::new()
    };

    // 可选字段：缺失或 null 都算没有；有的话必须合法
    let session_id = match params.get("sessionId") {
        None | Some(Value::Null) => None,
        Some(v) => match v.as_str().filter(|s| !s.is_empty()) {
            Some(s) => Some(s.to_string()),
            None => return Err("sessionId must be a non-empty string".into()),
        },
    };

    let extra_roots = match params.get("extraRoots") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .and_then(existing_absolute_dir)
                    .ok_or_else(|| extra_roots_error(item))
            })
            .collect::<Result<Vec<_>, _>>()?,
        // 不是数组时没有「那一项」，把整个值放进报错
        Some(other) => return Err(extra_roots_error(other)),
    };

    let images = match params.get("images") {
        None | Some(Value::Null) => Vec::new(),
        // 张数先于逐项校验：太多就直接拒绝，不去检查每一项
        Some(Value::Array(items)) if items.len() > MAX_IMAGES => {
            return Err(format!("too many images (max {MAX_IMAGES})"));
        }
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                // 报错里放那一项的 path；没有 path 时放整一项
                parse_image_ref(item).ok_or_else(|| images_error(item.get("path").unwrap_or(item)))
            })
            .collect::<Result<Vec<_>, _>>()?,
        // 不是数组时没有「那一项」，把整个值放进报错
        Some(other) => return Err(images_error(other)),
    };

    if !images.is_empty() && model.is_some() {
        return Err("images use the configured vision model".into());
    }
    Ok(RunStart {
        desktop: Desktop {
            action: v2.then_some(action),
            model,
        },
        run_id,
        cwd,
        prompt,
        session_id,
        extra_roots,
        images,
    })
}

/// `images` 的一项：`{path, mimeType}`，路径是已存在的绝对路径文件，类型在支持的图片类型里。
/// 只看文件在不在、类型对不对；大小和能不能读到 `run/start` 的运行任务里读文件时才知道
fn parse_image_ref(item: &Value) -> Option<ImageRef> {
    let path = Path::new(item.get("path")?.as_str()?);
    let mime_type = item.get("mimeType")?.as_str()?;
    (path.is_absolute() && path.is_file() && IMAGE_TYPES.contains(&mime_type)).then(|| ImageRef {
        path: path.to_path_buf(),
        mime_type: mime_type.to_string(),
    })
}

/// `images` 的报错：字符串原样给出，其他类型给 JSON 写法
fn images_error(shown: &Value) -> String {
    let shown = match shown.as_str() {
        Some(s) => s.to_string(),
        None => shown.to_string(),
    };
    // 类型列表要和 images::IMAGE_TYPES 保持一致
    format!(
        "images must be existing absolute files of type image/png, image/jpeg, image/gif \
         or image/webp: {shown}"
    )
}

/// `extraRoots` 的报错：字符串原样给出，其他类型给 JSON 写法
fn extra_roots_error(item: &Value) -> String {
    let shown = match item.as_str() {
        Some(s) => s.to_string(),
        None => item.to_string(),
    };
    format!("extraRoots must be existing absolute directories: {shown}")
}

/// 只取 `runId`（`run/cancel`、`approval` 相关方法用）
pub fn parse_run_id(params: &Value) -> Result<String, String> {
    non_empty_str(params, "runId")
        .map(str::to_string)
        .ok_or_else(|| "runId must be a non-empty string".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn desktop_controls_are_explicit_and_never_replay_prompts() {
        let cwd = tempfile::tempdir().unwrap();
        let mut params = json!({"runId":"r","cwd":cwd.path(),"model":"m2","prompt":"test"});
        assert!(parse_run_start(&params).is_err());
        params["protocolVersion"] = json!(2);
        assert_eq!(
            parse_run_start(&params).unwrap().desktop.model.as_deref(),
            Some("m2")
        );
        assert!(parse_action(&params, Action::Resume).is_err());
        params["model"] = json!("$KEY");
        assert!(parse_run_start(&params).is_err());
        params = json!({"runId":"r","cwd":cwd.path(),"protocolVersion":2});
        assert!(parse_action(&params, Action::Resume).is_err());
        params["sessionId"] = json!("s");
        assert!(parse_action(&params, Action::Verify).is_ok());
        params["prompt"] = json!("must not replay");
        assert!(parse_action(&params, Action::Resume).is_err());
        params["protocolVersion"] = json!(3);
        assert!(parse_run_start(&params).is_err());
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn test_parse_line_classifies_messages() {
        assert!(matches!(parse_line(r#"{"id":1,"method":"status"}"#),
            Some(Incoming::Request { ref method, .. }) if method == "status"));
        assert!(matches!(
            parse_line(r#"{"id":"a","result":{"decision":"allow"}}"#),
            Some(Incoming::Response {
                result: Some(_),
                error: None,
                ..
            })
        ));
        assert!(matches!(
            parse_line(r#"{"id":2,"error":{"code":-1,"message":"x"}}"#),
            Some(Incoming::Response {
                error: Some(WireError { code: -1, .. }),
                ..
            })
        ));
        assert!(parse_line(r#"{"method":"note"}"#).is_none());
        assert!(parse_line("not json").is_none());
        assert!(parse_line("[1,2]").is_none());
        assert!(parse_line(r#"{"id":3}"#).is_none());
    }

    #[test]
    fn test_encoders_write_one_line_without_jsonrpc() {
        let v: serde_json::Value =
            serde_json::from_str(&response(&json!(1), json!({"ok": true}))).unwrap();
        assert_eq!(v, json!({"id": 1, "result": {"ok": true}}));
        let v: serde_json::Value =
            serde_json::from_str(&error_response(&json!("x"), -32601, "unknown method foo"))
                .unwrap();
        assert_eq!(
            v,
            json!({"id": "x", "error": {"code": -32601, "message": "unknown method foo"}})
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&notification(
                "run/event",
                json!({"runId": "r"})
            ))
            .unwrap(),
            json!({"method": "run/event", "params": {"runId": "r"}})
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&request(7, "approval/request", json!({})))
                .unwrap(),
            json!({"id": 7, "method": "approval/request", "params": {}})
        );
        assert!(!notification("m", json!({"t": "a\nb"})).contains('\n'));
    }

    #[test]
    fn test_parse_run_start_accepts_and_rejects() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let ok = parse_run_start(&json!({"runId": "r1", "cwd": cwd, "prompt": "hi", "sessionId": "s_1", "extraRoots": [cwd]})).unwrap();
        assert_eq!(
            ok,
            RunStart {
                run_id: "r1".into(),
                cwd: dir.path().into(),
                prompt: "hi".into(),
                session_id: Some("s_1".into()),
                extra_roots: vec![dir.path().into()],
                images: vec![],
                desktop: Desktop::default(),
            }
        );
        assert_eq!(
            parse_run_start(&json!({"runId": "", "cwd": cwd, "prompt": "hi"})).unwrap_err(),
            "runId must be a non-empty string"
        );
        assert_eq!(
            parse_run_start(&json!({"runId": "r", "cwd": "rel", "prompt": "hi"})).unwrap_err(),
            "cwd must be an existing absolute directory"
        );
        assert_eq!(
            parse_run_start(&json!({"runId": "r", "cwd": cwd, "prompt": ""})).unwrap_err(),
            "prompt must be a non-empty string"
        );
        assert_eq!(
            parse_run_start(
                &json!({"runId": "r", "cwd": cwd, "prompt": "p", "extraRoots": ["/no/such/dir"]})
            )
            .unwrap_err(),
            "extraRoots must be existing absolute directories: /no/such/dir"
        );
        assert_eq!(parse_run_id(&json!({"runId": "r9"})).unwrap(), "r9");
        assert!(parse_run_id(&json!({})).is_err());
    }

    #[test]
    fn test_parse_line_edge_cases() {
        // id 可以是数字或字符串，其他类型和 null 视为没有 id
        assert!(parse_line(r#"{"id":null,"method":"status"}"#).is_none());
        assert!(parse_line(r#"{"id":[1],"method":"status"}"#).is_none());
        assert!(parse_line(r#"{"id":1,"method":5}"#).is_none());
        // 缺 params 的请求，params 为 null
        assert_eq!(
            parse_line(r#"{"id":"q","method":"status"}"#),
            Some(Incoming::Request {
                id: json!("q"),
                method: "status".into(),
                params: Value::Null,
            })
        );
        // `"error": null` 等同于没有 error；result 为 null 也是有效回应
        assert_eq!(
            parse_line(r#"{"id":1,"result":null,"error":null}"#),
            Some(Incoming::Response {
                id: json!(1),
                result: Some(Value::Null),
                error: None,
            })
        );
        // 错误对象残缺时也要产出回应，等待方才不会一直挂着
        assert_eq!(
            parse_line(r#"{"id":1,"error":"boom"}"#),
            Some(Incoming::Response {
                id: json!(1),
                result: None,
                error: Some(WireError {
                    code: 0,
                    message: String::new()
                }),
            })
        );
    }

    #[test]
    fn test_parse_run_start_optional_fields() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let base = |extra: Value| {
            let mut params = json!({"runId": "r", "cwd": cwd, "prompt": "p"});
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            params
        };
        // 缺省和 null 都算没有
        let none = parse_run_start(&base(json!({}))).unwrap();
        assert_eq!((none.session_id, none.extra_roots), (None, vec![]));
        assert!(none.images.is_empty());
        let nulls = parse_run_start(&base(json!({"sessionId": null, "extraRoots": null}))).unwrap();
        assert_eq!((nulls.session_id, nulls.extra_roots), (None, vec![]));
        // 有的话必须合法
        assert_eq!(
            parse_run_start(&base(json!({"sessionId": ""}))).unwrap_err(),
            "sessionId must be a non-empty string"
        );
        assert_eq!(
            parse_run_start(&base(json!({"sessionId": 3}))).unwrap_err(),
            "sessionId must be a non-empty string"
        );
        assert_eq!(
            parse_run_start(&base(json!({"extraRoots": [cwd, "relative"]}))).unwrap_err(),
            "extraRoots must be existing absolute directories: relative"
        );
        assert_eq!(
            parse_run_start(&base(json!({"extraRoots": "nope"}))).unwrap_err(),
            "extraRoots must be existing absolute directories: nope"
        );
        // cwd 不是目录（是文件）也要拒绝
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(
            parse_run_start(&json!({"runId": "r", "cwd": file.to_str().unwrap(), "prompt": "p"}))
                .unwrap_err(),
            "cwd must be an existing absolute directory"
        );
    }

    #[test]
    fn test_parse_run_start_images() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_str().unwrap();
        let png = dir.path().join("a.png");
        std::fs::write(&png, b"foo").unwrap();
        let png_str = png.to_str().unwrap();
        let with = |images: Value| {
            parse_run_start(&json!({"runId": "r", "cwd": cwd, "prompt": "p", "images": images}))
        };
        let refuse = |path: &str| {
            format!(
                "images must be existing absolute files of type image/png, image/jpeg, \
                 image/gif or image/webp: {path}"
            )
        };

        // 合法：路径和类型原样进到 RunStart
        let ok = with(json!([{"path": png_str, "mimeType": "image/png"}])).unwrap();
        assert_eq!(
            ok.images,
            vec![ImageRef {
                path: png.clone(),
                mime_type: "image/png".into()
            }]
        );
        // 四种类型都收
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            assert_eq!(
                with(json!([{"path": png_str, "mimeType": mime}]))
                    .unwrap()
                    .images[0]
                    .mime_type,
                mime
            );
        }

        // 张数上限：刚好 8 张收，9 张拒绝（先于逐项校验，所以第 9 项再坏也报张数）
        let item = json!({"path": png_str, "mimeType": "image/png"});
        assert_eq!(with(json!(vec![item.clone(); 8])).unwrap().images.len(), 8);
        assert_eq!(
            with(json!(vec![item.clone(); 9])).unwrap_err(),
            "too many images (max 8)"
        );
        let mut nine_with_a_bad_one = vec![item; 8];
        nine_with_a_bad_one.push(json!("x.png"));
        assert_eq!(
            with(json!(nine_with_a_bad_one)).unwrap_err(),
            "too many images (max 8)"
        );

        // 没有 images 键、null、空数组都是没有图片
        let params = json!({"runId": "r", "cwd": cwd, "prompt": "p"});
        assert!(parse_run_start(&params).unwrap().images.is_empty());
        assert!(with(Value::Null).unwrap().images.is_empty());
        assert!(with(json!([])).unwrap().images.is_empty());

        // 相对路径、目录、不存在、类型不对：报那一项的 path
        assert_eq!(
            with(json!([{"path": "a.png", "mimeType": "image/png"}])).unwrap_err(),
            refuse("a.png")
        );
        assert_eq!(
            with(json!([{"path": cwd, "mimeType": "image/png"}])).unwrap_err(),
            refuse(cwd)
        );
        let gone = dir.path().join("gone.png");
        assert_eq!(
            with(json!([{"path": gone.to_str().unwrap(), "mimeType": "image/png"}])).unwrap_err(),
            refuse(gone.to_str().unwrap())
        );
        assert_eq!(
            with(json!([{"path": png_str, "mimeType": "image/bmp"}])).unwrap_err(),
            refuse(png_str)
        );
        // 缺 mimeType 或类型不是字符串
        assert_eq!(
            with(json!([{"path": png_str}])).unwrap_err(),
            refuse(png_str)
        );
        assert_eq!(
            with(json!([{"path": png_str, "mimeType": 3}])).unwrap_err(),
            refuse(png_str)
        );

        // 好图后面跟一张坏图：报坏的那张
        assert_eq!(
            with(json!([
                {"path": png_str, "mimeType": "image/png"},
                {"path": "rel.jpg", "mimeType": "image/jpeg"},
            ]))
            .unwrap_err(),
            refuse("rel.jpg")
        );

        // 不是数组、项不是对象、path 不是字符串：字符串原样给出，其他给 JSON 写法
        assert_eq!(with(json!("x.png")).unwrap_err(), refuse("x.png"));
        assert_eq!(
            with(json!({"path": png_str})).unwrap_err(),
            refuse(&json!({"path": png_str}).to_string())
        );
        assert_eq!(with(json!(["x.png"])).unwrap_err(), refuse("x.png"));
        assert_eq!(with(json!([{"path": 5}])).unwrap_err(), refuse("5"));
        assert_eq!(
            with(json!([{"mimeType": "image/png"}])).unwrap_err(),
            refuse(r#"{"mimeType":"image/png"}"#)
        );
    }
}
