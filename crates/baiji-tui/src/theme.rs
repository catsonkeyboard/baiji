//! UI 主题

use ratatui::style::Color;

/// 配色方案（浅色/深色终端各一套）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub user: Color,
    pub assistant: Color,
    pub tool: Color,
    pub system: Color,
    pub accent: Color,
    pub error: Color,
    /// 用户消息整行的底色条（`❯` 行高亮背景）
    pub highlight: Color,
    /// Markdown 行内代码与代码块正文（单色，不做语法高亮）
    pub code: Color,
    /// 内联 diff：新增行 `+`
    pub diff_add: Color,
    /// 内联 diff：删除行 `-`
    pub diff_del: Color,
}

impl Theme {
    /// 深色主题（默认）：近黑底上的三档灰 + 少量彩色强调（Grok/Claude Code 风格）
    pub fn dark() -> Self {
        Self {
            user: Color::White,      // `❯ ` 前缀加粗，靠符号而非颜色区分
            assistant: Color::Gray,  // 回答正文：中灰
            tool: Color::Yellow,     // ● 工具活动
            system: Color::DarkGray, // 元信息/边框/⎿ 结果
            accent: Color::Cyan,
            error: Color::Red,
            highlight: Color::Rgb(38, 38, 38), // #262626 用户消息底条
            code: Color::Rgb(206, 145, 120),   // 暖橙（#CE9178）
            diff_add: Color::Rgb(100, 200, 100),
            diff_del: Color::Rgb(220, 105, 105),
        }
    }

    /// 浅色主题
    pub fn light() -> Self {
        Self {
            user: Color::Black,
            assistant: Color::Rgb(60, 60, 60), // 深灰
            tool: Color::Rgb(180, 110, 0),     // 深黄
            system: Color::Rgb(130, 130, 130),
            accent: Color::Blue,
            error: Color::Rgb(200, 0, 0),
            highlight: Color::Rgb(228, 228, 228), // 浅灰用户消息底条
            code: Color::Rgb(163, 21, 21),        // 深红（#A31515）
            diff_add: Color::Rgb(0, 128, 0),
            diff_del: Color::Rgb(180, 30, 30),
        }
    }

    /// 按配置名解析（未知值回退 dark）
    pub fn parse(name: &str) -> Self {
        match name.to_ascii_lowercase().as_str() {
            "light" => Self::light(),
            "ocean" => Self {
                accent: Color::Rgb(93, 211, 238),
                assistant: Color::Rgb(199, 220, 238),
                system: Color::Rgb(137, 164, 190),
                highlight: Color::Rgb(24, 52, 75),
                code: Color::Rgb(168, 219, 255),
                tool: Color::Rgb(246, 191, 101),
                ..Self::dark()
            },
            "forest" => Self {
                accent: Color::Rgb(128, 218, 169),
                assistant: Color::Rgb(211, 229, 206),
                system: Color::Rgb(143, 173, 154),
                highlight: Color::Rgb(30, 60, 47),
                code: Color::Rgb(229, 207, 151),
                tool: Color::Rgb(166, 207, 241),
                ..Self::dark()
            },
            "plum" => Self {
                accent: Color::Rgb(220, 166, 255),
                assistant: Color::Rgb(230, 217, 246),
                system: Color::Rgb(171, 149, 196),
                highlight: Color::Rgb(58, 39, 79),
                code: Color::Rgb(250, 187, 178),
                tool: Color::Rgb(145, 217, 224),
                ..Self::dark()
            },
            _ => Self::dark(),
        }
    }
}

impl Default for Theme {
    fn default() -> Self {
        Self::dark()
    }
}

impl Theme {
    pub fn from_config(ui: &baiji_app::config::UiConfig) -> Self {
        let mut theme = Self::parse(&ui.theme);
        for (key, s) in &ui.colors {
            let Some(hex) = s
                .strip_prefix('#')
                .filter(|v| v.len() == 6)
                .and_then(|v| u32::from_str_radix(v, 16).ok())
            else {
                continue;
            };
            let target = match key.as_str() {
                "user" => &mut theme.user,
                "assistant" => &mut theme.assistant,
                "tool" => &mut theme.tool,
                "system" => &mut theme.system,
                "accent" => &mut theme.accent,
                "error" => &mut theme.error,
                "highlight" => &mut theme.highlight,
                "code" => &mut theme.code,
                "diff_add" => &mut theme.diff_add,
                "diff_del" => &mut theme.diff_del,
                _ => continue,
            };
            *target = Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
        }
        theme
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_theme_parse() {
        assert_eq!(Theme::parse("dark"), Theme::dark());
        assert_eq!(Theme::parse("light"), Theme::light());
        assert_eq!(Theme::parse("Light"), Theme::light());
        assert_eq!(Theme::parse("whatever"), Theme::dark());
        assert_ne!(Theme::dark(), Theme::light());
    }
}
