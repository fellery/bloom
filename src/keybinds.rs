//! Keyboard actions and the user-editable keymap.
//!
//! Action is the closed set of things a key can do; the keymap is a lookup from
//! chord to action, so rebinding never touches the code that performs one.
//!
//! Bindings serialize as text rather than key codes, so a config file stays
//! readable and portable across layouts. Only keys in CODE_NAMES can be
//! bound: any other key saved as "Unknown" and was lost on the next launch.
//!
//! Loading applies the user's own bindings first, and a default fills in only
//! when its key is still free. Defaults for actions added after the file was
//! written used to land on keys the user had already taken, and which of the
//! two fired then depended on HashMap order.

use std::collections::HashMap;

use iced::keyboard::{
    self,
    key::{self, Physical},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    Next,
    Previous,
    ToggleFullscreen,
    FocusScale,
    PasteFromClipboard,
    NewCanvas,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomPreset(u8),
    UiScaleUp,
    UiScaleDown,
    UiScaleReset,
    RotateCw,
    RotateCcw,
    FlipHorizontal,
    FlipVertical,
    ToolSelect,
    ToolCrop,
    ToolDraw,
    ToolText,
    BrushSizeUp,
    BrushSizeDown,
    ToolErase,
    ToolShape,
    TogglePlayback,
    FrameFirst,
    FrameLast,
    FrameNext,
    FramePrev,
    ToggleMute,
    SpeedUp,
    SpeedDown,
    ToggleInfoPanel,
    ToggleEditPanel,
    ToggleCheckerboard,
    TogglePixelGrid,
    ToggleBottomBar,
    ShowOriginal,
    Undo,
    Redo,
    OpenMedia,
    CopyImage,
    ExportImage,
    MoveToTrash,
    CopyEdits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCategory {
    Navigation,
    View,
    Tools,
    Playback,
}

impl KeyCategory {
    pub fn all() -> &'static [KeyCategory] {
        &[
            KeyCategory::Navigation,
            KeyCategory::View,
            KeyCategory::Tools,
            KeyCategory::Playback,
        ]
    }

    pub fn label(&self) -> &'static str {
        match self {
            KeyCategory::Navigation => "Navigation",
            KeyCategory::View => "View & Zoom",
            KeyCategory::Tools => "Tools",
            KeyCategory::Playback => "Playback",
        }
    }
}

impl Action {
    pub fn label_with_detail(&self) -> String {
        match self {
            Self::Next => "Next image".into(),
            Self::Previous => "Previous image".into(),
            Self::ToggleFullscreen => "Toggle fullscreen".into(),
            Self::FocusScale => "Focus zoom entry".into(),
            Self::PasteFromClipboard => "Paste from clipboard".into(),
            Self::NewCanvas => "New canvas".into(),
            Self::ZoomIn => "Zoom in".into(),
            Self::ZoomOut => "Zoom out".into(),
            Self::ZoomFit => "Fit to viewport".into(),
            Self::ZoomPreset(n) => format!("Zoom {}×", n),
            Self::UiScaleUp => "UI scale up".into(),
            Self::UiScaleDown => "UI scale down".into(),
            Self::UiScaleReset => "UI scale reset".into(),
            Self::RotateCw => "Rotate clockwise".into(),
            Self::RotateCcw => "Rotate counter-clockwise".into(),
            Self::FlipHorizontal => "Flip horizontally".into(),
            Self::FlipVertical => "Flip vertically".into(),
            Self::ToolSelect => "Select tool".into(),
            Self::ToolCrop => "Crop tool".into(),
            Self::ToolDraw => "Draw tool".into(),
            Self::ToolText => "Text tool".into(),
            Self::BrushSizeUp => "Brush size up".into(),
            Self::BrushSizeDown => "Brush size down".into(),
            Self::ToolErase => "Eraser tool".into(),
            Self::ToolShape => "Shape tool".into(),
            Self::TogglePlayback => "Toggle playback".into(),
            Self::FrameFirst => "First frame".into(),
            Self::FrameLast => "Last frame".into(),
            Self::FrameNext => "Next frame".into(),
            Self::FramePrev => "Previous frame".into(),
            Self::ToggleMute => "Toggle mute".into(),
            Self::SpeedUp => "Faster playback".into(),
            Self::SpeedDown => "Slower playback".into(),
            Self::ToggleInfoPanel => "Toggle info panel".into(),
            Self::ToggleEditPanel => "Toggle edit panel".into(),
            Self::ToggleCheckerboard => "Toggle checkerboard".into(),
            Self::TogglePixelGrid => "Toggle pixel grid".into(),
            Self::ToggleBottomBar => "Toggle bottom bar".into(),
            Self::ShowOriginal => "Show original (hold)".into(),
            Self::Undo => "Undo".into(),
            Self::Redo => "Redo".into(),
            Self::OpenMedia => "Open media".into(),
            Self::CopyImage => "Copy image".into(),
            Self::ExportImage => "Export image".into(),
            Self::MoveToTrash => crate::app::MOVE_TO_TRASH.into(),
            Self::CopyEdits => "Copy edits".into(),
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::Next => "Go to the next file in the folder",
            Self::Previous => "Go to the previous file in the folder",
            Self::ToggleFullscreen => "Switch between windowed and fullscreen mode",
            Self::FocusScale => "Focus the zoom percentage entry field",
            Self::PasteFromClipboard => "Load an image from the clipboard",
            Self::NewCanvas => "Start a blank white canvas to draw on",
            Self::ZoomIn => "Increase zoom level",
            Self::ZoomOut => "Decrease zoom level",
            Self::ZoomFit => "Fit the image to the viewport",
            Self::ZoomPreset(_) => "Jump to a fixed zoom multiplier",
            Self::UiScaleUp => "Increase the application UI scale",
            Self::UiScaleDown => "Decrease the application UI scale",
            Self::UiScaleReset => "Reset the application UI scale to 100%",
            Self::RotateCw => "Rotate the image 90° clockwise",
            Self::RotateCcw => "Rotate the image 90° counter-clockwise",
            Self::FlipHorizontal => "Mirror the image left to right",
            Self::FlipVertical => "Mirror the image top to bottom",
            Self::ToolSelect => "Switch to the select tool",
            Self::ToolCrop => "Switch to the crop tool",
            Self::ToolDraw => "Switch to the draw tool",
            Self::ToolText => "Switch to the text tool",
            Self::BrushSizeUp => "Increase the draw tool brush size",
            Self::BrushSizeDown => "Decrease the draw tool brush size",
            Self::ToolErase => "Switch to the eraser, which rubs out drawing strokes",
            Self::ToolShape => {
                "Switch to the shape tool for rectangles, ellipses, lines and arrows"
            }
            Self::TogglePlayback => "Pause or resume animation playback",
            Self::FrameFirst => "Jump to the first frame",
            Self::FrameLast => "Jump to the last frame",
            Self::FrameNext => "Step forward one frame",
            Self::FramePrev => "Step back one frame",
            Self::ToggleMute => "Mute or unmute audio",
            Self::SpeedUp => "Play video and animations faster, up to 2x",
            Self::SpeedDown => "Play video and animations slower, down to 0.5x",
            Self::ToggleInfoPanel => "Show or hide the image info panel",
            Self::ToggleEditPanel => "Show or hide the edit panel",
            Self::ToggleCheckerboard => "Show or hide the checkerboard background",
            Self::TogglePixelGrid => "Show or hide the pixel grid",
            Self::ToggleBottomBar => "Show or hide the bottom toolbar",
            Self::ShowOriginal => "Hold to see the image without its edits",
            Self::Undo => "Take back the last change to the edit stack",
            Self::Redo => "Put back the last change you undid",
            Self::OpenMedia => "Open a media file from disk",
            Self::CopyImage => "Copy the current image to the clipboard",
            Self::ExportImage => "Export the current image to a file",
            Self::MoveToTrash => "Delete the file on show, recoverably, and show the next one",
            Self::CopyEdits => "Copy the edit stack as text; paste it onto any image with Ctrl+V",
        }
    }

    pub fn category(&self) -> KeyCategory {
        match self {
            Self::Next
            | Self::Previous
            | Self::ToggleFullscreen
            | Self::PasteFromClipboard
            | Self::NewCanvas
            | Self::OpenMedia
            | Self::CopyImage
            | Self::ExportImage
            | Self::MoveToTrash
            | Self::CopyEdits => KeyCategory::Navigation,
            Self::RotateCw
            | Self::RotateCcw
            | Self::FlipHorizontal
            | Self::FlipVertical
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomFit
            | Self::ZoomPreset(_)
            | Self::FocusScale
            | Self::UiScaleUp
            | Self::UiScaleDown
            | Self::UiScaleReset
            | Self::ToggleInfoPanel
            | Self::ToggleEditPanel
            | Self::ToggleCheckerboard
            | Self::TogglePixelGrid
            | Self::ToggleBottomBar
            | Self::ShowOriginal => KeyCategory::View,
            Self::ToolSelect
            | Self::ToolCrop
            | Self::ToolDraw
            | Self::ToolText
            | Self::BrushSizeUp
            | Self::BrushSizeDown
            | Self::ToolErase
            | Self::ToolShape
            | Self::Undo
            | Self::Redo => KeyCategory::Tools,
            Self::TogglePlayback
            | Self::FrameFirst
            | Self::FrameLast
            | Self::FrameNext
            | Self::FramePrev
            | Self::ToggleMute
            | Self::SpeedUp
            | Self::SpeedDown => KeyCategory::Playback,
        }
    }

    pub fn is_visible(&self) -> bool {
        Self::all_visible().contains(self)
    }

    pub fn all_visible() -> &'static [Action] {
        &[
            Action::Next,
            Action::Previous,
            Action::ToggleFullscreen,
            Action::OpenMedia,
            Action::CopyImage,
            Action::PasteFromClipboard,
            Action::NewCanvas,
            Action::ExportImage,
            Action::MoveToTrash,
            Action::CopyEdits,
            Action::RotateCw,
            Action::RotateCcw,
            Action::FlipHorizontal,
            Action::FlipVertical,
            Action::ZoomIn,
            Action::ZoomOut,
            Action::ZoomFit,
            Action::ZoomPreset(1),
            Action::ZoomPreset(2),
            Action::ZoomPreset(3),
            Action::ZoomPreset(4),
            Action::ZoomPreset(5),
            Action::ZoomPreset(6),
            Action::ZoomPreset(7),
            Action::ZoomPreset(8),
            Action::ZoomPreset(9),
            Action::FocusScale,
            Action::UiScaleUp,
            Action::UiScaleDown,
            Action::UiScaleReset,
            Action::ToggleInfoPanel,
            Action::ToggleEditPanel,
            Action::ToggleCheckerboard,
            Action::TogglePixelGrid,
            Action::ToggleBottomBar,
            Action::ShowOriginal,
            Action::ToolSelect,
            Action::ToolCrop,
            Action::ToolDraw,
            Action::ToolText,
            Action::BrushSizeUp,
            Action::BrushSizeDown,
            Action::ToolErase,
            Action::ToolShape,
            Action::Undo,
            Action::Redo,
            Action::TogglePlayback,
            Action::FrameFirst,
            Action::FramePrev,
            Action::FrameNext,
            Action::FrameLast,
            Action::ToggleMute,
            Action::SpeedDown,
            Action::SpeedUp,
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyBinding {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub code: key::Code,
}

impl KeyBinding {
    pub fn matches(&self, physical_key: &Physical, modifiers: &keyboard::Modifiers) -> bool {
        if let Physical::Code(code) = physical_key {
            code == &self.code
                && modifiers.control() == self.ctrl
                && modifiers.shift() == self.shift
                && modifiers.alt() == self.alt
        } else {
            false
        }
    }

    fn display_with(&self, key: fn(key::Code) -> &'static str) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        s.push_str(key(self.code));
        s
    }

    pub fn display(&self) -> String {
        self.display_with(code_name)
    }

    pub fn display_pretty(&self) -> String {
        self.display_with(code_display)
    }

    pub fn from_str(s: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut shift = false;
        let mut alt = false;
        let mut parts = s.split('+').peekable();
        loop {
            match parts.peek() {
                Some(&"Ctrl") => {
                    ctrl = true;
                    parts.next();
                }
                Some(&"Shift") => {
                    shift = true;
                    parts.next();
                }
                Some(&"Alt") => {
                    alt = true;
                    parts.next();
                }
                _ => break,
            }
        }
        let code = name_to_code(parts.next()?)?;
        Some(Self {
            ctrl,
            shift,
            alt,
            code,
        })
    }
}

const CODE_NAMES: &[(key::Code, &str)] = &[
    (key::Code::ArrowRight, "ArrowRight"),
    (key::Code::ArrowLeft, "ArrowLeft"),
    (key::Code::ArrowUp, "ArrowUp"),
    (key::Code::ArrowDown, "ArrowDown"),
    (key::Code::Equal, "Equal"),
    (key::Code::Minus, "Minus"),
    (key::Code::Digit0, "0"),
    (key::Code::Digit1, "1"),
    (key::Code::Digit2, "2"),
    (key::Code::Digit3, "3"),
    (key::Code::Digit4, "4"),
    (key::Code::Digit5, "5"),
    (key::Code::Digit6, "6"),
    (key::Code::Digit7, "7"),
    (key::Code::Digit8, "8"),
    (key::Code::Digit9, "9"),
    (key::Code::KeyA, "A"),
    (key::Code::KeyB, "B"),
    (key::Code::KeyC, "C"),
    (key::Code::KeyD, "D"),
    (key::Code::KeyE, "E"),
    (key::Code::KeyF, "F"),
    (key::Code::KeyG, "G"),
    (key::Code::KeyH, "H"),
    (key::Code::KeyI, "I"),
    (key::Code::KeyJ, "J"),
    (key::Code::KeyK, "K"),
    (key::Code::KeyL, "L"),
    (key::Code::KeyM, "M"),
    (key::Code::KeyN, "N"),
    (key::Code::KeyO, "O"),
    (key::Code::KeyP, "P"),
    (key::Code::KeyQ, "Q"),
    (key::Code::KeyR, "R"),
    (key::Code::KeyS, "S"),
    (key::Code::KeyT, "T"),
    (key::Code::KeyU, "U"),
    (key::Code::KeyV, "V"),
    (key::Code::KeyW, "W"),
    (key::Code::KeyX, "X"),
    (key::Code::KeyY, "Y"),
    (key::Code::KeyZ, "Z"),
    (key::Code::Space, "Space"),
    (key::Code::Enter, "Enter"),
    (key::Code::Escape, "Escape"),
    (key::Code::Backspace, "Backspace"),
    (key::Code::Tab, "Tab"),
    (key::Code::Delete, "Delete"),
    (key::Code::Home, "Home"),
    (key::Code::End, "End"),
    (key::Code::PageUp, "PageUp"),
    (key::Code::PageDown, "PageDown"),
    (key::Code::F1, "F1"),
    (key::Code::F2, "F2"),
    (key::Code::F3, "F3"),
    (key::Code::F4, "F4"),
    (key::Code::F5, "F5"),
    (key::Code::F6, "F6"),
    (key::Code::F7, "F7"),
    (key::Code::F8, "F8"),
    (key::Code::F9, "F9"),
    (key::Code::F10, "F10"),
    (key::Code::F11, "F11"),
    (key::Code::F12, "F12"),
    (key::Code::BracketLeft, "BracketLeft"),
    (key::Code::BracketRight, "BracketRight"),
    (key::Code::Backslash, "Backslash"),
    (key::Code::Semicolon, "Semicolon"),
    (key::Code::Quote, "Quote"),
    (key::Code::Comma, "Comma"),
    (key::Code::Period, "Period"),
    (key::Code::Slash, "Slash"),
    (key::Code::Backquote, "Backquote"),
    (key::Code::Numpad0, "Numpad0"),
    (key::Code::Numpad1, "Numpad1"),
    (key::Code::Numpad2, "Numpad2"),
    (key::Code::Numpad3, "Numpad3"),
    (key::Code::Numpad4, "Numpad4"),
    (key::Code::Numpad5, "Numpad5"),
    (key::Code::Numpad6, "Numpad6"),
    (key::Code::Numpad7, "Numpad7"),
    (key::Code::Numpad8, "Numpad8"),
    (key::Code::Numpad9, "Numpad9"),
    (key::Code::NumpadAdd, "NumpadAdd"),
    (key::Code::NumpadSubtract, "NumpadSubtract"),
    (key::Code::NumpadMultiply, "NumpadMultiply"),
    (key::Code::NumpadDivide, "NumpadDivide"),
    (key::Code::NumpadDecimal, "NumpadDecimal"),
    (key::Code::NumpadEnter, "NumpadEnter"),
    (key::Code::NumpadEqual, "NumpadEqual"),
    (key::Code::NumpadComma, "NumpadComma"),
    (key::Code::Insert, "Insert"),
    (key::Code::PrintScreen, "PrintScreen"),
    (key::Code::Pause, "Pause"),
    (key::Code::ScrollLock, "ScrollLock"),
    (key::Code::NumLock, "NumLock"),
    (key::Code::CapsLock, "CapsLock"),
    (key::Code::ContextMenu, "ContextMenu"),
    (key::Code::F13, "F13"),
    (key::Code::F14, "F14"),
    (key::Code::F15, "F15"),
    (key::Code::F16, "F16"),
    (key::Code::F17, "F17"),
    (key::Code::F18, "F18"),
    (key::Code::F19, "F19"),
    (key::Code::F20, "F20"),
    (key::Code::F21, "F21"),
    (key::Code::F22, "F22"),
    (key::Code::F23, "F23"),
    (key::Code::F24, "F24"),
    (key::Code::IntlBackslash, "IntlBackslash"),
    (key::Code::IntlRo, "IntlRo"),
    (key::Code::IntlYen, "IntlYen"),
    (key::Code::Convert, "Convert"),
    (key::Code::NonConvert, "NonConvert"),
    (key::Code::KanaMode, "KanaMode"),
    (key::Code::Lang1, "Lang1"),
    (key::Code::Lang2, "Lang2"),
    (key::Code::MediaPlayPause, "MediaPlayPause"),
    (key::Code::MediaTrackNext, "MediaTrackNext"),
    (key::Code::MediaTrackPrevious, "MediaTrackPrevious"),
    (key::Code::MediaStop, "MediaStop"),
    (key::Code::AudioVolumeMute, "AudioVolumeMute"),
    (key::Code::AudioVolumeUp, "AudioVolumeUp"),
    (key::Code::AudioVolumeDown, "AudioVolumeDown"),
];

fn code_name(code: key::Code) -> &'static str {
    CODE_NAMES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or("Unknown", |(_, n)| n)
}

pub fn is_bindable(code: key::Code) -> bool {
    CODE_NAMES.iter().any(|(c, _)| *c == code)
}

fn code_display(code: key::Code) -> &'static str {
    match code {
        key::Code::Numpad0 => "Num 0",
        key::Code::Numpad1 => "Num 1",
        key::Code::Numpad2 => "Num 2",
        key::Code::Numpad3 => "Num 3",
        key::Code::Numpad4 => "Num 4",
        key::Code::Numpad5 => "Num 5",
        key::Code::Numpad6 => "Num 6",
        key::Code::Numpad7 => "Num 7",
        key::Code::Numpad8 => "Num 8",
        key::Code::Numpad9 => "Num 9",
        key::Code::NumpadAdd => "Num +",
        key::Code::NumpadSubtract => "Num -",
        key::Code::NumpadMultiply => "Num *",
        key::Code::NumpadDivide => "Num /",
        key::Code::NumpadDecimal => "Num .",
        key::Code::NumpadEnter => "Num Enter",
        key::Code::NumpadEqual => "Num =",
        key::Code::NumpadComma => "Num ,",
        key::Code::ArrowRight => "Right",
        key::Code::ArrowLeft => "Left",
        key::Code::ArrowUp => "Up",
        key::Code::ArrowDown => "Down",
        key::Code::Equal => "=",
        key::Code::Minus => "-",
        key::Code::BracketLeft => "[",
        key::Code::BracketRight => "]",
        key::Code::Backslash => "\\",
        key::Code::Semicolon => ";",
        key::Code::Quote => "'",
        key::Code::Comma => ",",
        key::Code::Period => ".",
        key::Code::Slash => "/",
        key::Code::Backquote => "`",
        key::Code::Digit0 => "0",
        key::Code::Digit1 => "1",
        key::Code::Digit2 => "2",
        key::Code::Digit3 => "3",
        key::Code::Digit4 => "4",
        key::Code::Digit5 => "5",
        key::Code::Digit6 => "6",
        key::Code::Digit7 => "7",
        key::Code::Digit8 => "8",
        key::Code::Digit9 => "9",
        _ => code_name(code),
    }
}

fn name_to_code(s: &str) -> Option<key::Code> {
    CODE_NAMES.iter().find(|(_, n)| *n == s).map(|(c, _)| *c)
}

#[derive(Debug, Clone)]
pub struct Keymap {
    bindings: HashMap<Action, KeyBinding>,
}

impl Default for Keymap {
    fn default() -> Self {
        let c = |code| KeyBinding {
            ctrl: true,
            shift: false,
            alt: false,
            code,
        };
        let n = |code| KeyBinding {
            ctrl: false,
            shift: false,
            alt: false,
            code,
        };
        let mut m = HashMap::new();
        m.insert(Action::Next, n(key::Code::ArrowRight));
        m.insert(Action::Previous, n(key::Code::ArrowLeft));
        m.insert(Action::ToggleFullscreen, n(key::Code::KeyF));
        m.insert(Action::FocusScale, n(key::Code::KeyZ));
        m.insert(Action::PasteFromClipboard, c(key::Code::KeyV));
        m.insert(Action::NewCanvas, c(key::Code::KeyN));
        let cs = |code| KeyBinding {
            ctrl: true,
            shift: true,
            alt: false,
            code,
        };
        m.insert(Action::ZoomIn, n(key::Code::Equal));
        m.insert(Action::ZoomOut, n(key::Code::Minus));
        m.insert(Action::ZoomFit, c(key::Code::Digit0));
        m.insert(Action::UiScaleUp, cs(key::Code::Equal));
        m.insert(Action::UiScaleDown, cs(key::Code::Minus));
        m.insert(Action::UiScaleReset, cs(key::Code::Digit0));
        m.insert(Action::RotateCw, n(key::Code::KeyR));
        m.insert(
            Action::RotateCcw,
            KeyBinding {
                ctrl: false,
                shift: true,
                alt: false,
                code: key::Code::KeyR,
            },
        );
        let shifted = |code| KeyBinding {
            ctrl: false,
            shift: true,
            alt: false,
            code,
        };
        m.insert(Action::FlipHorizontal, shifted(key::Code::KeyH));
        m.insert(Action::FlipVertical, shifted(key::Code::KeyV));
        m.insert(Action::ToolSelect, n(key::Code::KeyS));
        m.insert(Action::ToolCrop, n(key::Code::KeyC));
        m.insert(Action::ToolDraw, n(key::Code::KeyD));
        m.insert(Action::ToolText, n(key::Code::KeyT));
        m.insert(Action::BrushSizeUp, n(key::Code::BracketRight));
        m.insert(Action::BrushSizeDown, n(key::Code::BracketLeft));
        m.insert(Action::ToolErase, n(key::Code::KeyX));
        m.insert(Action::ToolShape, n(key::Code::KeyU));
        m.insert(Action::TogglePlayback, n(key::Code::Space));
        m.insert(Action::FrameFirst, n(key::Code::Home));
        m.insert(Action::FrameLast, n(key::Code::End));
        m.insert(Action::FrameNext, n(key::Code::Period));
        m.insert(Action::FramePrev, n(key::Code::Comma));
        m.insert(Action::ToggleMute, n(key::Code::KeyM));
        m.insert(Action::SpeedUp, shifted(key::Code::Period));
        m.insert(Action::SpeedDown, shifted(key::Code::Comma));
        m.insert(Action::ToggleInfoPanel, n(key::Code::KeyI));
        m.insert(Action::ToggleEditPanel, n(key::Code::KeyE));
        m.insert(Action::ToggleCheckerboard, n(key::Code::KeyB));
        m.insert(Action::TogglePixelGrid, n(key::Code::KeyG));
        m.insert(Action::ToggleBottomBar, n(key::Code::KeyH));
        m.insert(Action::ShowOriginal, n(key::Code::Backslash));
        m.insert(Action::Undo, c(key::Code::KeyZ));
        m.insert(Action::Redo, c(key::Code::KeyY));
        m.insert(Action::OpenMedia, c(key::Code::KeyO));
        m.insert(Action::CopyImage, c(key::Code::KeyC));
        m.insert(Action::ExportImage, c(key::Code::KeyE));
        m.insert(Action::MoveToTrash, n(key::Code::Delete));
        m.insert(Action::CopyEdits, cs(key::Code::KeyC));
        let digit_codes = [
            key::Code::Digit1,
            key::Code::Digit2,
            key::Code::Digit3,
            key::Code::Digit4,
            key::Code::Digit5,
            key::Code::Digit6,
            key::Code::Digit7,
            key::Code::Digit8,
            key::Code::Digit9,
        ];
        for (i, code) in digit_codes.into_iter().enumerate() {
            m.insert(Action::ZoomPreset(i as u8 + 1), c(code));
        }
        Self { bindings: m }
    }
}

impl Keymap {
    pub fn resolve(
        &self,
        physical_key: &Physical,
        modifiers: &keyboard::Modifiers,
    ) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(_, b)| b.matches(physical_key, modifiers))
            .map(|(a, _)| *a)
    }

    pub fn binding_for(&self, action: &Action) -> Option<&KeyBinding> {
        self.bindings.get(action)
    }

    pub fn set(&mut self, action: Action, binding: KeyBinding) -> Vec<Action> {
        let mut displaced = Vec::new();
        self.bindings.retain(|a, b| {
            if *b == binding && *a != action {
                displaced.push(*a);
                false
            } else {
                true
            }
        });
        self.bindings.insert(action, binding);
        displaced
    }

    pub fn remove(&mut self, action: &Action) {
        self.bindings.remove(action);
    }
}

#[derive(Serialize, Deserialize, Default)]
pub(crate) struct KeymapFile {
    pub next: Option<String>,
    pub previous: Option<String>,
    pub toggle_fullscreen: Option<String>,
    pub focus_scale: Option<String>,
    pub paste_from_clipboard: Option<String>,
    pub new_canvas: Option<String>,
    pub zoom_in: Option<String>,
    pub zoom_out: Option<String>,
    pub zoom_fit: Option<String>,
    pub zoom_preset_1: Option<String>,
    pub zoom_preset_2: Option<String>,
    pub zoom_preset_3: Option<String>,
    pub zoom_preset_4: Option<String>,
    pub zoom_preset_5: Option<String>,
    pub zoom_preset_6: Option<String>,
    pub zoom_preset_7: Option<String>,
    pub zoom_preset_8: Option<String>,
    pub zoom_preset_9: Option<String>,
    pub ui_scale_up: Option<String>,
    pub ui_scale_down: Option<String>,
    pub ui_scale_reset: Option<String>,
    pub rotate_cw: Option<String>,
    pub rotate_ccw: Option<String>,
    pub flip_horizontal: Option<String>,
    pub flip_vertical: Option<String>,
    pub tool_select: Option<String>,
    pub tool_crop: Option<String>,
    pub tool_draw: Option<String>,
    pub tool_text: Option<String>,
    pub brush_size_up: Option<String>,
    pub brush_size_down: Option<String>,
    pub tool_erase: Option<String>,
    pub tool_shape: Option<String>,
    pub toggle_playback: Option<String>,
    pub frame_first: Option<String>,
    pub frame_last: Option<String>,
    pub frame_next: Option<String>,
    pub frame_prev: Option<String>,
    pub toggle_mute: Option<String>,
    pub speed_up: Option<String>,
    pub speed_down: Option<String>,
    pub toggle_info_panel: Option<String>,
    pub toggle_edit_panel: Option<String>,
    pub toggle_checkerboard: Option<String>,
    pub toggle_pixel_grid: Option<String>,
    pub toggle_bottom_bar: Option<String>,
    pub show_original: Option<String>,
    pub undo: Option<String>,
    pub redo: Option<String>,
    pub open_media: Option<String>,
    pub copy_image: Option<String>,
    pub export_image: Option<String>,
    pub move_to_trash: Option<String>,
    pub copy_edits: Option<String>,
}

impl From<&Keymap> for KeymapFile {
    fn from(km: &Keymap) -> Self {
        let bind = |a: Action| {
            Some(
                km.bindings
                    .get(&a)
                    .map(|kb| kb.display())
                    .unwrap_or_default(),
            )
        };
        Self {
            next: bind(Action::Next),
            previous: bind(Action::Previous),
            toggle_fullscreen: bind(Action::ToggleFullscreen),
            focus_scale: bind(Action::FocusScale),
            paste_from_clipboard: bind(Action::PasteFromClipboard),
            new_canvas: bind(Action::NewCanvas),
            zoom_in: bind(Action::ZoomIn),
            zoom_out: bind(Action::ZoomOut),
            zoom_fit: bind(Action::ZoomFit),
            zoom_preset_1: bind(Action::ZoomPreset(1)),
            zoom_preset_2: bind(Action::ZoomPreset(2)),
            zoom_preset_3: bind(Action::ZoomPreset(3)),
            zoom_preset_4: bind(Action::ZoomPreset(4)),
            zoom_preset_5: bind(Action::ZoomPreset(5)),
            zoom_preset_6: bind(Action::ZoomPreset(6)),
            zoom_preset_7: bind(Action::ZoomPreset(7)),
            zoom_preset_8: bind(Action::ZoomPreset(8)),
            zoom_preset_9: bind(Action::ZoomPreset(9)),
            ui_scale_up: bind(Action::UiScaleUp),
            ui_scale_down: bind(Action::UiScaleDown),
            ui_scale_reset: bind(Action::UiScaleReset),
            rotate_cw: bind(Action::RotateCw),
            rotate_ccw: bind(Action::RotateCcw),
            flip_horizontal: bind(Action::FlipHorizontal),
            flip_vertical: bind(Action::FlipVertical),
            tool_select: bind(Action::ToolSelect),
            tool_crop: bind(Action::ToolCrop),
            tool_draw: bind(Action::ToolDraw),
            tool_text: bind(Action::ToolText),
            brush_size_up: bind(Action::BrushSizeUp),
            brush_size_down: bind(Action::BrushSizeDown),
            tool_erase: bind(Action::ToolErase),
            tool_shape: bind(Action::ToolShape),
            toggle_playback: bind(Action::TogglePlayback),
            frame_first: bind(Action::FrameFirst),
            frame_last: bind(Action::FrameLast),
            frame_next: bind(Action::FrameNext),
            frame_prev: bind(Action::FramePrev),
            toggle_mute: bind(Action::ToggleMute),
            speed_up: bind(Action::SpeedUp),
            speed_down: bind(Action::SpeedDown),
            toggle_info_panel: bind(Action::ToggleInfoPanel),
            toggle_edit_panel: bind(Action::ToggleEditPanel),
            toggle_checkerboard: bind(Action::ToggleCheckerboard),
            toggle_pixel_grid: bind(Action::TogglePixelGrid),
            toggle_bottom_bar: bind(Action::ToggleBottomBar),
            show_original: bind(Action::ShowOriginal),
            undo: bind(Action::Undo),
            redo: bind(Action::Redo),
            open_media: bind(Action::OpenMedia),
            copy_image: bind(Action::CopyImage),
            export_image: bind(Action::ExportImage),
            move_to_trash: bind(Action::MoveToTrash),
            copy_edits: bind(Action::CopyEdits),
        }
    }
}

impl From<KeymapFile> for Keymap {
    fn from(f: KeymapFile) -> Self {
        let defaults = Keymap::default();
        let entries = [
            (f.next, Action::Next),
            (f.previous, Action::Previous),
            (f.toggle_fullscreen, Action::ToggleFullscreen),
            (f.focus_scale, Action::FocusScale),
            (f.paste_from_clipboard, Action::PasteFromClipboard),
            (f.new_canvas, Action::NewCanvas),
            (f.zoom_in, Action::ZoomIn),
            (f.zoom_out, Action::ZoomOut),
            (f.zoom_fit, Action::ZoomFit),
            (f.zoom_preset_1, Action::ZoomPreset(1)),
            (f.zoom_preset_2, Action::ZoomPreset(2)),
            (f.zoom_preset_3, Action::ZoomPreset(3)),
            (f.zoom_preset_4, Action::ZoomPreset(4)),
            (f.zoom_preset_5, Action::ZoomPreset(5)),
            (f.zoom_preset_6, Action::ZoomPreset(6)),
            (f.zoom_preset_7, Action::ZoomPreset(7)),
            (f.zoom_preset_8, Action::ZoomPreset(8)),
            (f.zoom_preset_9, Action::ZoomPreset(9)),
            (f.ui_scale_up, Action::UiScaleUp),
            (f.ui_scale_down, Action::UiScaleDown),
            (f.ui_scale_reset, Action::UiScaleReset),
            (f.rotate_cw, Action::RotateCw),
            (f.rotate_ccw, Action::RotateCcw),
            (f.flip_horizontal, Action::FlipHorizontal),
            (f.flip_vertical, Action::FlipVertical),
            (f.tool_select, Action::ToolSelect),
            (f.tool_crop, Action::ToolCrop),
            (f.tool_draw, Action::ToolDraw),
            (f.tool_text, Action::ToolText),
            (f.brush_size_up, Action::BrushSizeUp),
            (f.brush_size_down, Action::BrushSizeDown),
            (f.tool_erase, Action::ToolErase),
            (f.tool_shape, Action::ToolShape),
            (f.toggle_playback, Action::TogglePlayback),
            (f.frame_first, Action::FrameFirst),
            (f.frame_last, Action::FrameLast),
            (f.frame_next, Action::FrameNext),
            (f.frame_prev, Action::FramePrev),
            (f.toggle_mute, Action::ToggleMute),
            (f.speed_up, Action::SpeedUp),
            (f.speed_down, Action::SpeedDown),
            (f.toggle_info_panel, Action::ToggleInfoPanel),
            (f.toggle_edit_panel, Action::ToggleEditPanel),
            (f.toggle_checkerboard, Action::ToggleCheckerboard),
            (f.toggle_pixel_grid, Action::TogglePixelGrid),
            (f.toggle_bottom_bar, Action::ToggleBottomBar),
            (f.show_original, Action::ShowOriginal),
            (f.undo, Action::Undo),
            (f.redo, Action::Redo),
            (f.open_media, Action::OpenMedia),
            (f.copy_image, Action::CopyImage),
            (f.export_image, Action::ExportImage),
            (f.move_to_trash, Action::MoveToTrash),
            (f.copy_edits, Action::CopyEdits),
        ];
        let mut bindings: HashMap<Action, KeyBinding> = HashMap::new();
        let mut defaulted = Vec::new();
        for (raw, action) in entries {
            match raw.as_deref().map(|s| (s, KeyBinding::from_str(s))) {
                Some(("", _)) => {}
                Some((_, Some(binding))) => {
                    if !bindings.values().any(|b| *b == binding) {
                        bindings.insert(action, binding);
                    }
                }
                Some((_, None)) | None => defaulted.push(action),
            }
        }
        for action in defaulted {
            if let Some(binding) = defaults.bindings.get(&action)
                && !bindings.values().any(|b| b == binding)
            {
                bindings.insert(action, *binding);
            }
        }
        Self { bindings }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_with_a_default_key_can_be_rebound_in_preferences() {
        let hidden: Vec<String> = Keymap::default()
            .bindings
            .keys()
            .filter(|a| !a.is_visible())
            .map(|a| a.label_with_detail())
            .collect();
        assert!(
            hidden.is_empty(),
            "these have a default key but no row in preferences, so the user \
             can neither see nor change it: {hidden:?}"
        );
    }

    #[test]
    fn plain_plus_and_minus_zoom_and_the_ui_scale_needs_ctrl_shift() {
        let km = Keymap::default();
        let none = keyboard::Modifiers::empty();
        let ctrl_shift = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        let code = |c| Physical::Code(c);
        assert_eq!(
            km.resolve(&code(key::Code::Equal), &none),
            Some(Action::ZoomIn)
        );
        assert_eq!(
            km.resolve(&code(key::Code::Minus), &none),
            Some(Action::ZoomOut)
        );
        assert_eq!(
            km.resolve(&code(key::Code::Equal), &ctrl_shift),
            Some(Action::UiScaleUp)
        );
        assert_eq!(
            km.resolve(&code(key::Code::Minus), &ctrl_shift),
            Some(Action::UiScaleDown)
        );
        assert_eq!(
            km.resolve(&code(key::Code::Digit0), &ctrl_shift),
            Some(Action::UiScaleReset)
        );
    }

    #[test]
    fn a_saved_keymap_keeps_the_zoom_keys_it_was_saved_with() {
        let km = load(
            "zoom_in = \"Ctrl+Equal\"\nzoom_out = \"Ctrl+Minus\"\nui_scale_up = \"Equal\"\nui_scale_down = \"Minus\"\n",
        );
        let none = keyboard::Modifiers::empty();
        assert_eq!(
            km.resolve(&Physical::Code(key::Code::Equal), &none),
            Some(Action::UiScaleUp)
        );
        assert_eq!(
            km.resolve(
                &Physical::Code(key::Code::Equal),
                &keyboard::Modifiers::CTRL
            ),
            Some(Action::ZoomIn)
        );
    }

    fn plain(code: key::Code) -> KeyBinding {
        KeyBinding {
            ctrl: false,
            shift: false,
            alt: false,
            code,
        }
    }

    fn load(text: &str) -> Keymap {
        Keymap::from(toml::from_str::<KeymapFile>(text).unwrap())
    }

    #[test]
    fn numpad_and_other_extra_keys_survive_a_save_and_load() {
        for code in [
            key::Code::Numpad0,
            key::Code::Numpad9,
            key::Code::NumpadAdd,
            key::Code::NumpadSubtract,
            key::Code::NumpadEnter,
            key::Code::Insert,
            key::Code::F13,
            key::Code::IntlBackslash,
        ] {
            let mut keymap = Keymap::default();
            keymap.set(Action::ZoomIn, plain(code));
            let file = toml::to_string(&KeymapFile::from(&keymap)).unwrap();
            assert_eq!(
                load(&file).binding_for(&Action::ZoomIn),
                Some(&plain(code)),
                "{code:?} saved as {file}"
            );
        }
    }

    #[test]
    fn a_key_without_a_name_cannot_be_bound() {
        assert!(is_bindable(key::Code::NumpadAdd));
        assert!(!is_bindable(key::Code::LaunchMail));
    }

    #[test]
    fn a_new_default_never_takes_a_key_the_user_already_bound() {
        for _ in 0..20 {
            let keymap = load("next = \"BracketRight\"\n");
            assert_eq!(keymap.binding_for(&Action::BrushSizeUp), None);
            assert_eq!(
                keymap.resolve(
                    &Physical::Code(key::Code::BracketRight),
                    &Default::default()
                ),
                Some(Action::Next)
            );
        }
    }

    #[test]
    fn an_unreadable_saved_binding_falls_back_to_the_default() {
        let keymap = load("zoom_in = \"Unknown\"\n");
        assert_eq!(
            keymap.binding_for(&Action::ZoomIn),
            Keymap::default().binding_for(&Action::ZoomIn)
        );
    }
}
