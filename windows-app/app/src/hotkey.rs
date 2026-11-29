//! A combinação de teclas que inicia e para a transmissão, em qualquer programa.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const F1: u16 = 0x70;
const F4: u16 = F1 + 3;
const F12: u16 = F1 + 11;
const F24: u16 = F1 + 23;

/// Teclas com nome: como é gravada, como aparece e o código no Windows.
const NAMED: [(&str, &str, u16); 11] = [
    ("Space", "Espaço", 0x20),
    ("PageUp", "Page Up", 0x21),
    ("PageDown", "Page Down", 0x22),
    ("End", "End", 0x23),
    ("Home", "Home", 0x24),
    ("Left", "Seta para a esquerda", 0x25),
    ("Up", "Seta para cima", 0x26),
    ("Right", "Seta para a direita", 0x27),
    ("Down", "Seta para baixo", 0x28),
    ("Insert", "Insert", 0x2D),
    ("Delete", "Delete", 0x2E),
];

const UNSUPPORTED: &str = "Use letras, números, F1 a F24, setas, Insert, Delete, Home, End, Page Up, Page Down ou Espaço.";
const NEEDS_MODIFIER: &str = "Combine com Ctrl ou Alt, para a tecla continuar funcionando sozinha.";
const ALTGR: &str = "Ctrl+Alt é o AltGr do teclado. Acrescente Shift ou use outra combinação.";
const RESERVED_F12: &str = "O Windows reserva a tecla F12.";
const CLOSES_WINDOWS: &str = "Alt+F4 fecha janelas.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// Código da tecla no Windows.
    code: u16,
}

impl Default for Hotkey {
    fn default() -> Self {
        // F9.
        Self { ctrl: true, alt: false, shift: true, code: F1 + 8 }
    }
}

impl Hotkey {
    /// `key` é o nome da tecla, como `A`, `7`, `F9` ou `PageUp`. O erro explica por que
    /// a combinação não serve.
    pub fn new(ctrl: bool, alt: bool, shift: bool, key: &str) -> Result<Self, &'static str> {
        let code = code_of(key).ok_or(UNSUPPORTED)?;
        let function = (F1..=F24).contains(&code);
        if code == F12 {
            return Err(RESERVED_F12);
        }
        if code == F4 && alt && !ctrl && !shift {
            return Err(CLOSES_WINDOWS);
        }
        // Uma letra sozinha (ou só com Shift) deixaria de ser digitada em todo lugar.
        if !function && !ctrl && !alt {
            return Err(NEEDS_MODIFIER);
        }
        if !function && ctrl && alt && !shift {
            return Err(ALTGR);
        }
        Ok(Self { ctrl, alt, shift, code })
    }

    pub fn code(self) -> u16 {
        self.code
    }

    /// Texto gravado na configuração.
    fn saved(self) -> String {
        self.join(key_name(self.code, false))
    }

    fn join(self, key: String) -> String {
        let mut text = String::new();
        for (held, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if held {
                text.push_str(name);
            }
        }
        text + &key
    }
}

/// Como a pessoa lê: `Ctrl+Shift+F9`.
impl fmt::Display for Hotkey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.join(key_name(self.code, true)))
    }
}

impl FromStr for Hotkey {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut parts = text.split('+').rev();
        let key = parts.next().unwrap_or_default();
        let (mut ctrl, mut alt, mut shift) = (false, false, false);
        for part in parts {
            match part {
                "Ctrl" => ctrl = true,
                "Alt" => alt = true,
                "Shift" => shift = true,
                _ => return Err(UNSUPPORTED),
            }
        }
        Self::new(ctrl, alt, shift, key)
    }
}

impl Serialize for Hotkey {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.saved())
    }
}

/// Um texto inválido volta ao padrão, sem descartar o resto da configuração.
impl<'de> Deserialize<'de> for Hotkey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Ok(text.parse().unwrap_or_else(|problem| {
            log::warn!("atalho \"{text}\" ignorado: {problem}");
            Self::default()
        }))
    }
}

fn code_of(key: &str) -> Option<u16> {
    if let [byte] = key.as_bytes() {
        // Letras maiúsculas e dígitos têm o próprio código.
        return (byte.is_ascii_uppercase() || byte.is_ascii_digit()).then_some(u16::from(*byte));
    }
    if let Some(number) = key.strip_prefix('F').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&number).then(|| F1 + number - 1);
    }
    NAMED.iter().find(|(name, ..)| *name == key).map(|(.., code)| *code)
}

fn key_name(code: u16, shown: bool) -> String {
    if let Some((name, label, _)) = NAMED.iter().find(|(.., named)| *named == code) {
        return (if shown { label } else { name }).to_string();
    }
    if (F1..=F24).contains(&code) {
        return format!("F{}", code - F1 + 1);
    }
    char::from_u32(code.into()).map_or_else(String::new, String::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_shortcut_older_versions_used() {
        assert_eq!(Hotkey::default().to_string(), "Ctrl+Shift+F9");
        assert_eq!(Hotkey::default().code(), 0x78);
    }

    #[test]
    fn saved_text_reads_back_the_same() {
        for key in ["A", "7", "F1", "F24", "PageUp", "Left", "Space", "F"] {
            let hotkey = Hotkey::new(true, false, true, key).unwrap();
            assert_eq!(hotkey.saved().parse(), Ok(hotkey), "{key}");
        }
        let arrow = Hotkey::new(false, true, false, "Up").unwrap();
        assert_eq!(
            (arrow.saved().as_str(), arrow.to_string().as_str()),
            ("Alt+Up", "Alt+Seta para cima")
        );
    }

    #[test]
    fn refuses_combinations_that_would_break_typing_or_windows() {
        assert_eq!(Hotkey::new(false, false, false, "K"), Err(NEEDS_MODIFIER));
        assert_eq!(Hotkey::new(false, false, true, "K"), Err(NEEDS_MODIFIER));
        assert_eq!(Hotkey::new(true, true, false, "Q"), Err(ALTGR));
        assert_eq!(Hotkey::new(true, false, false, "F12"), Err(RESERVED_F12));
        assert_eq!(Hotkey::new(false, true, false, "F4"), Err(CLOSES_WINDOWS));
        for key in ["Escape", "Tab", "Minus", "F25", "F0", "a", ""] {
            assert_eq!(Hotkey::new(true, false, false, key), Err(UNSUPPORTED), "{key}");
        }
    }

    #[test]
    fn function_keys_may_be_used_alone() {
        assert_eq!(Hotkey::new(false, false, false, "F8").unwrap().to_string(), "F8");
        assert!(Hotkey::new(true, true, false, "F8").is_ok());
        assert!(Hotkey::new(true, true, true, "Q").is_ok());
    }
}
