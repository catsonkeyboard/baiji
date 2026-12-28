use super::Lang;
use baiji_app::vision::Error;

pub(crate) enum Word {
    Title,
    Review,
    Usage,
    Blocked,
    Loading,
    Empty,
    Model,
    Edit,
    Ready,
    Keys,
    Send,
    Metadata,
    Refs,
    Missing,
}
impl Lang {
    pub(crate) fn image(self, word: Word) -> &'static str {
        use Word::*;
        let (en, zh) = match word {
            Title => ("Attached images", "图片附件"),
            Review => ("Review before sending", "发送前预览"),
            Usage => (
                "Use /image add <path>, paste, capture, model <id>, remove <n> or clear.",
                "用法 /image add <路径>、paste、capture、model <模型>、remove <序号> 或 clear",
            ),
            Blocked => (
                "Use a regular message while idle. Manage images with F4 or discard them with /image clear.",
                "请在空闲时发送普通消息。F4 管理图片，/image clear 清空图片。",
            ),
            Loading => ("Preparing image…  Esc cancel", "正在准备图片…  Esc 取消"),
            Empty => (
                "Attach @photo.png or use /image add <path>. Ctrl+V pastes an image. Ctrl+G selects a screen region.",
                "输入 @图片.png 或 /image add <路径>。Ctrl+V 粘贴图片，Ctrl+G 选择截图区域。",
            ),
            Model => ("Vision model", "视觉模型"),
            Edit => (
                "Model ID for this request · Enter apply · Ctrl+U clear · Esc cancel",
                "本次模型 ID · Enter 应用 · Ctrl+U 清空 · Esc 取消",
            ),
            Ready => ("Enter / Esc return to draft", "Enter / Esc 返回草稿"),
            Keys => (
                "←→ select  d remove  x clear  m model",
                "←→ 选择  d 移除  x 清空  m 模型",
            ),
            Send => (
                "y send all  Esc return to draft",
                "y 发送全部  Esc 返回草稿",
            ),
            Metadata => (
                "Original files, including metadata and any additional frames, will be sent. Preview shows the first frame.",
                "发送原文件，包括元数据和其他帧。预览只显示首帧。",
            ),
            Refs => ("Text references", "文本引用"),
            Missing => ("Press m to choose a model", "按 m 选择模型"),
        };
        if self == Self::Zh { zh } else { en }
    }
    pub(crate) fn image_count(self, n: usize) -> String {
        if self == Self::Zh {
            format!("{n} 张图片")
        } else {
            format!("{n} image(s)")
        }
    }
    pub(crate) fn image_error(self, e: Error) -> String {
        if self == Self::En {
            return e.to_string();
        }
        match e {
            Error::Path => "请使用工作区内可读取且未排除的图片，不支持符号链接。",
            Error::Format => "支持 PNG、JPEG、GIF、WebP，内容必须与扩展名相符。",
            Error::Decode => "图片损坏或无法解码。",
            Error::Dimensions => "图片超过 2400 万像素或单边超过 16384 像素。",
            Error::Count => "每次请求最多 8 张图片。",
            Error::Size => "单张图片不能超过 20 MiB。",
            Error::Total => "图片总大小不能超过 40 MiB。",
            Error::Unavailable => "无法读取图片剪贴板或启动选区截图。",
            Error::Cancelled => "已取消截图或剪贴板中没有可用图片。",
            Error::Model => "请设置 vision_model 或按 m 为本次请求选择视觉模型。",
        }
        .into()
    }
}
