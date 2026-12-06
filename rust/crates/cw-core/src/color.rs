use std::env;
use std::io::IsTerminal;

pub const BOLD: &str = "1";
pub const DIM: &str = "2";
pub const YELLOW: &str = "33";
pub const RESET: &str = "0";

#[derive(Debug, Clone, Copy)]
pub struct ColorConfig {
    pub enabled: bool,
    pub has_256: bool,
}

impl ColorConfig {
    pub fn from_env() -> Self {
        let tty = std::io::stdout().is_terminal();
        let override_val = env::var("CROSSWEAVE_COLOR")
            .unwrap_or_else(|_| "auto".to_string())
            .trim()
            .to_ascii_lowercase();

        let enabled = if matches!(override_val.as_str(), "never" | "no" | "off" | "0") {
            false
        } else if matches!(override_val.as_str(), "always" | "force" | "on" | "1") {
            true
        } else {
            tty && env::var_os("NO_COLOR").is_none()
                && env::var("TERM")
                    .map(|t| !t.eq_ignore_ascii_case("dumb"))
                    .unwrap_or(true)
        };

        let term = env::var("TERM").unwrap_or_default();
        let colorterm = env::var("COLORTERM")
            .unwrap_or_default()
            .to_ascii_lowercase();
        let has_256 =
            term.contains("256color") || matches!(colorterm.as_str(), "truecolor" | "24bit");

        Self { enabled, has_256 }
    }

    pub fn disabled() -> Self {
        Self {
            enabled: false,
            has_256: false,
        }
    }

    pub fn paint(&self, text: &str, codes: &[&str]) -> String {
        if !self.enabled || codes.is_empty() {
            return text.to_string();
        }
        let mut out = String::with_capacity(text.len() + 16);
        for c in codes {
            out.push_str("\x1b[");
            out.push_str(c);
            out.push('m');
        }
        out.push_str(text);
        out.push_str("\x1b[0m");
        out
    }

    pub fn tool_color(&self, tool: &str) -> &'static str {
        if self.has_256 {
            match tool {
                "claude" => "214",
                "codex" => "114",
                "kimi" => "117",
                "step" => "141",
                "zcode" => "110",
                "codebuddy" => "75",
                "workbuddy" => "176",
                "pi" => "180",
                "opencode" => "252",
                "agy" => "39",
                "kiro" => "208",
                _ => "37",
            }
        } else {
            match tool {
                "claude" => "33",
                "codex" => "32",
                "kimi" => "36",
                "step" => "35",
                "zcode" => "34",
                "codebuddy" => "94",
                "workbuddy" => "95",
                "pi" => "93",
                "opencode" => "37",
                "agy" => "36",
                "kiro" => "31",
                _ => "37",
            }
        }
    }
}
