//! Clean-room parser for plain-text `.mproject` UI widget hierarchy files.
//!
//! Each `.mproject` file describes a tree of UI widgets (`Project`, `RootWindow`,
//! `Composite`, `ScrollWindow`, `ImageFace`, `TextFace`, `ToolTipFace`, `ModelFace`,
//! `CarFace`, `ColorFace`, `ColorChipFace`, ...) with explicit pixel geometries,
//! colors, texture paths, localized string keys, scroll interpolation ratios, and
//! 3D icon camera/lighting parameters.

use crate::{Error, Result};

/// Pixel rectangle (`x, y, width, height`) in native `640×480` (or parent canvas) coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl MRect {
    pub fn center(self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
}

/// Parsed typed property value inside an `.mproject` widget block.
#[derive(Debug, Clone, PartialEq)]
pub enum MValue {
    Str(String),
    Num(f32),
    Rect(MRect),
    Region([f32; 4]),
    Vec3([f32; 3]),
    Nums(Vec<f32>),
    Rgba([u8; 4]),
    Array(Vec<MValue>),
    Raw(String),
}

impl MValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_num(&self) -> Option<f32> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_rect(&self) -> Option<MRect> {
        match self {
            Self::Rect(r) => Some(*r),
            _ => None,
        }
    }

    pub fn as_rgba_f32(&self) -> Option<[f32; 4]> {
        match self {
            Self::Rgba([r, g, b, a]) => Some([
                *r as f32 / 255.0,
                *g as f32 / 255.0,
                *b as f32 / 255.0,
                *a as f32 / 255.0,
            ]),
            Self::Array(items) => items.first().and_then(Self::as_rgba_f32),
            _ => None,
        }
    }

    pub fn as_vec3(&self) -> Option<[f32; 3]> {
        match self {
            Self::Vec3(v) => Some(*v),
            Self::Nums(v) if v.len() >= 3 => Some([v[0], v[1], v[2]]),
            Self::Array(items) if items.len() >= 3 => {
                Some([items[0].as_num()?, items[1].as_num()?, items[2].as_num()?])
            }
            _ => None,
        }
    }

    pub fn as_vec4(&self) -> Option<[f32; 4]> {
        match self {
            Self::Nums(v) if v.len() >= 4 => Some([v[0], v[1], v[2], v[3]]),
            Self::Array(items) if items.len() >= 4 => Some([
                items[0].as_num()?,
                items[1].as_num()?,
                items[2].as_num()?,
                items[3].as_num()?,
            ]),
            _ => None,
        }
    }
}

/// Extracted 3D icon camera & lighting description from a `ModelFace` widget.
#[derive(Debug, Clone)]
pub struct MModelFaceSpec {
    pub model_set_path: String,
    pub geometry: MRect,
    /// Euler rotation in degrees (`rx, ry, rz`).
    pub model_rotate: [f32; 3],
    /// Camera vertical field-of-view parameter in degrees (default `7.3`).
    pub view_angle: f32,
    pub camera_trans: [f32; 3],
    pub camera_rotate: [f32; 3],
    /// Directional light 0 vector (`x, y, z, w`).
    pub l0_pos: [f32; 4],
    pub l0_amb: [f32; 4],
    pub l0_dif: [f32; 4],
    pub l0_spe: [f32; 4],
}

impl Default for MModelFaceSpec {
    fn default() -> Self {
        Self {
            model_set_path: String::new(),
            geometry: MRect {
                x: 0.0,
                y: 0.0,
                w: 96.0,
                h: 80.0,
            },
            model_rotate: [15.0, 30.0, 0.0],
            view_angle: 7.3,
            camera_trans: [0.0, 7.2, 14.0],
            camera_rotate: [-25.0, 0.0, 0.0],
            l0_pos: [0.0, 0.63, 0.78, 0.0],
            l0_amb: [0.45, 0.45, 0.45, 1.0],
            l0_dif: [1.0, 1.0, 1.0, 1.0],
            l0_spe: [0.5, 0.5, 0.5, 1.0],
        }
    }
}

/// One node in an `.mproject` UI widget hierarchy.
#[derive(Debug, Clone)]
pub struct MWidget {
    pub kind: String,
    pub props: Vec<(String, MValue)>,
    pub children: Vec<MWidget>,
}

impl MWidget {
    pub fn prop(&self, key: &str) -> Option<&MValue> {
        self.props.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn name(&self) -> &str {
        self.prop("name").and_then(MValue::as_str).unwrap_or("")
    }

    pub fn rect(&self) -> Option<MRect> {
        self.prop("geometry").and_then(MValue::as_rect)
    }

    pub fn clip(&self) -> bool {
        self.prop("clip").and_then(MValue::as_num).unwrap_or(0.0) != 0.0
    }

    pub fn can_focus(&self) -> bool {
        self.prop("can_focus").and_then(MValue::as_num).unwrap_or(0.0) != 0.0
    }

    pub fn visible(&self) -> bool {
        self.prop("visible").and_then(MValue::as_num).unwrap_or(1.0) != 0.0
    }

    pub fn is_face(&self) -> bool {
        self.prop("is_face").and_then(MValue::as_num).unwrap_or(1.0) != 0.0
    }

    pub fn opacity(&self) -> f32 {
        self.prop("opacity").and_then(MValue::as_num).unwrap_or(1.0)
    }

    pub fn color_rgba(&self) -> Option<[f32; 4]> {
        self.prop("color").and_then(MValue::as_rgba_f32)
    }

    pub fn text_color(&self) -> Option<[f32; 4]> {
        self.prop("text_color").and_then(MValue::as_rgba_f32)
    }

    pub fn shadow_color(&self) -> Option<[f32; 4]> {
        self.prop("shadow_color").and_then(MValue::as_rgba_f32)
    }

    pub fn text(&self) -> Option<&str> {
        self.prop("text").and_then(MValue::as_str)
    }

    pub fn text_key(&self) -> Option<&str> {
        self.prop("key").and_then(MValue::as_str)
    }

    pub fn tooltip_key(&self) -> Option<&str> {
        self.prop("tooltip_key").and_then(MValue::as_str)
    }

    pub fn font(&self) -> Option<&str> {
        self.prop("font").and_then(MValue::as_str)
    }

    pub fn align(&self) -> Option<i32> {
        self.prop("align").and_then(MValue::as_num).map(|v| v.round() as i32)
    }

    pub fn scale_xy(&self) -> (f32, f32) {
        let sx = self.prop("scale_x").and_then(MValue::as_num).unwrap_or(1.0);
        let sy = self.prop("scale_y").and_then(MValue::as_num).unwrap_or(1.0);
        (sx, sy)
    }

    pub fn image_path(&self) -> Option<&str> {
        self.prop("image_path").and_then(MValue::as_str)
    }

    pub fn interpolate_ratio(&self) -> Option<f32> {
        self.prop("interpolate_ratio").and_then(MValue::as_num)
    }

    pub fn model_face(&self) -> Option<MModelFaceSpec> {
        if self.kind != "ModelFace" {
            return None;
        }
        let path = self.prop("model_set_path").and_then(MValue::as_str)?;
        let def = MModelFaceSpec::default();
        Some(MModelFaceSpec {
            model_set_path: path.to_string(),
            geometry: self.rect().unwrap_or(def.geometry),
            model_rotate: self
                .prop("model_rotate")
                .and_then(MValue::as_vec3)
                .unwrap_or(def.model_rotate),
            view_angle: self
                .prop("view_angle")
                .and_then(MValue::as_num)
                .unwrap_or(def.view_angle),
            camera_trans: self
                .prop("camera_trans")
                .and_then(MValue::as_vec3)
                .unwrap_or(def.camera_trans),
            camera_rotate: self
                .prop("camera_rotate")
                .and_then(MValue::as_vec3)
                .unwrap_or(def.camera_rotate),
            l0_pos: self
                .prop("l0_pos")
                .and_then(MValue::as_vec4)
                .unwrap_or(def.l0_pos),
            l0_amb: self
                .prop("l0_amb")
                .and_then(MValue::as_rgba_f32)
                .unwrap_or(def.l0_amb),
            l0_dif: self
                .prop("l0_dif")
                .and_then(MValue::as_rgba_f32)
                .unwrap_or(def.l0_dif),
            l0_spe: self
                .prop("l0_spe")
                .and_then(MValue::as_rgba_f32)
                .unwrap_or(def.l0_spe),
        })
    }

    pub fn find_child(&self, name: &str) -> Option<&MWidget> {
        self.children.iter().find(|c| c.name() == name)
    }

    pub fn find_descendant(&self, name: &str) -> Option<&MWidget> {
        for c in &self.children {
            if c.name() == name {
                return Some(c);
            }
            if let Some(found) = c.find_descendant(name) {
                return Some(found);
            }
        }
        None
    }

    pub fn find_root(&self, name: &str) -> Option<&MWidget> {
        self.children
            .iter()
            .find(|c| c.kind == "RootWindow" && c.name() == name)
    }

    pub fn collect_kind<'a>(&'a self, kind: &str, out: &mut Vec<&'a MWidget>) {
        if self.kind == kind {
            out.push(self);
        }
        for c in &self.children {
            c.collect_kind(kind, out);
        }
    }
}

/// Top-level parsed `.mproject` file.
#[derive(Debug, Clone)]
pub struct MProject {
    pub root: MWidget,
}

impl MProject {
    pub fn parse_bytes(bytes: &[u8]) -> Result<Self> {
        // `.mproject` files are plain ASCII with occasional non-UTF8 Shift-JIS comment/text bytes.
        let text = String::from_utf8_lossy(bytes);
        Self::parse(&text)
    }

    pub fn parse(src: &str) -> Result<Self> {
        let mut p = Parser::new(src);
        p.skip_ws();
        let root = p.parse_widget()?;
        Ok(Self { root })
    }

    pub fn name(&self) -> &str {
        self.root.name()
    }

    pub fn find_root(&self, name: &str) -> Option<&MWidget> {
        self.root.find_root(name)
    }

    pub fn roots(&self) -> impl Iterator<Item = &MWidget> {
        self.root.children.iter().filter(|c| c.kind == "RootWindow")
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
        }
    }

    #[inline]
    fn eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/' && self.bytes.get(self.pos + 1) == Some(&b'/') {
                while let Some(c) = self.peek() {
                    self.pos += 1;
                    if c == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, want: u8) -> Result<()> {
        self.skip_ws();
        match self.peek() {
            Some(b) if b == want => {
                self.pos += 1;
                Ok(())
            }
            other => Err(Error::Format(format!(
                "mproject expected '{}' at byte {}, got {:?}",
                want as char,
                self.pos,
                other.map(|c| c as char)
            ))),
        }
    }

    fn parse_ident(&mut self) -> Result<&'a str> {
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b':' || b == b'.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(Error::Format(format!(
                "mproject expected identifier at byte {}",
                self.pos
            )));
        }
        Ok(&self.src[start..self.pos])
    }

    fn parse_quoted_string(&mut self) -> Result<String> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if let Some(esc) = self.peek() {
                    self.pos += 1;
                    match esc {
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        other => out.push(other as char),
                    }
                    continue;
                }
            }
            // Advance full UTF-8 character safely when non-ASCII appears.
            if b < 0x80 {
                out.push(b as char);
            } else {
                let start = self.pos - 1;
                while self.pos < self.bytes.len() && !self.src.is_char_boundary(self.pos) {
                    self.pos += 1;
                }
                out.push_str(&self.src[start..self.pos]);
            }
        }
        Err(Error::Format("unterminated string in mproject".to_string()))
    }

    /// Consume a `{ ... }` block as raw inner text, respecting nested braces and quotes.
    fn parse_raw_braced(&mut self) -> Result<&'a str> {
        self.expect_byte(b'{')?;
        let start = self.pos;
        let mut depth = 1usize;
        let mut in_str = false;
        while let Some(b) = self.peek() {
            self.pos += 1;
            if in_str {
                if b == b'\\' && !self.eof() {
                    self.pos += 1;
                } else if b == b'"' {
                    in_str = false;
                }
                continue;
            }
            match b {
                b'"' => in_str = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(&self.src[start..self.pos - 1]);
                    }
                }
                _ => {}
            }
        }
        Err(Error::Format("unterminated '{' block in mproject".to_string()))
    }

    fn parse_bracket_len(&mut self) -> Result<usize> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let n = self.src[start..self.pos]
            .parse::<usize>()
            .map_err(|_| Error::Format(format!("invalid array length at byte {start}")))?;
        self.expect_byte(b']')?;
        Ok(n)
    }

    fn parse_widget(&mut self) -> Result<MWidget> {
        let kind = self.parse_ident()?.to_string();
        self.expect_byte(b'{')?;
        let mut props = Vec::new();
        let mut children = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                break;
            }
            if self.eof() {
                return Err(Error::Format(format!(
                    "unexpected EOF inside widget '{kind}'"
                )));
            }
            let field = self.parse_ident()?.to_string();
            self.skip_ws();
            if field == "children" && self.peek() == Some(b'[') {
                let _count = self.parse_bracket_len()?;
                self.expect_byte(b'{')?;
                loop {
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        break;
                    }
                    if self.eof() {
                        return Err(Error::Format(
                            "unexpected EOF inside children block".to_string(),
                        ));
                    }
                    children.push(self.parse_widget()?);
                }
                continue;
            }
            let val = self.parse_value()?;
            props.push((field, val));
        }
        Ok(MWidget {
            kind,
            props,
            children,
        })
    }

    fn parse_value(&mut self) -> Result<MValue> {
        self.skip_ws();
        if self.peek() == Some(b'[') {
            let count = self.parse_bracket_len()?;
            self.expect_byte(b'{')?;
            let mut items = Vec::with_capacity(count.min(64));
            loop {
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    break;
                }
                if self.eof() {
                    return Err(Error::Format("unexpected EOF inside array value".to_string()));
                }
                items.push(self.parse_value()?);
            }
            return Ok(MValue::Array(items));
        }
        if self.peek() == Some(b'{') {
            let raw = self.parse_raw_braced()?.trim().to_string();
            return Ok(MValue::Raw(raw));
        }

        let ty = self.parse_ident()?;
        self.skip_ws();
        // Occasionally a typed array appears as `Type [N] { ... }`.
        if self.peek() == Some(b'[') {
            let count = self.parse_bracket_len()?;
            self.expect_byte(b'{')?;
            let mut items = Vec::with_capacity(count.min(64));
            loop {
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    break;
                }
                if self.eof() {
                    return Err(Error::Format("unexpected EOF inside typed array".to_string()));
                }
                items.push(self.parse_value()?);
            }
            return Ok(MValue::Array(items));
        }

        match ty {
            "string" => {
                self.expect_byte(b'{')?;
                self.skip_ws();
                let s = if self.peek() == Some(b'"') {
                    self.parse_quoted_string()?
                } else {
                    String::new()
                };
                self.expect_byte(b'}')?;
                Ok(MValue::Str(s))
            }
            "digit" => {
                let raw = self.parse_raw_braced()?.trim();
                let n = raw.parse::<f32>().unwrap_or(0.0);
                Ok(MValue::Num(n))
            }
            "rectangle" => {
                let nums = parse_f32_list(self.parse_raw_braced()?);
                if nums.len() >= 4 {
                    Ok(MValue::Rect(MRect {
                        x: nums[0],
                        y: nums[1],
                        w: nums[2],
                        h: nums[3],
                    }))
                } else {
                    Ok(MValue::Rect(MRect::default()))
                }
            }
            "region" => {
                let nums = parse_f32_list(self.parse_raw_braced()?);
                let arr = [
                    nums.first().copied().unwrap_or(0.0),
                    nums.get(1).copied().unwrap_or(0.0),
                    nums.get(2).copied().unwrap_or(0.0),
                    nums.get(3).copied().unwrap_or(0.0),
                ];
                Ok(MValue::Region(arr))
            }
            "vector3" => {
                let nums = parse_f32_list(self.parse_raw_braced()?);
                Ok(MValue::Vec3([
                    nums.first().copied().unwrap_or(0.0),
                    nums.get(1).copied().unwrap_or(0.0),
                    nums.get(2).copied().unwrap_or(0.0),
                ]))
            }
            "vector" | "vector4" | "vector2" => {
                let nums = parse_f32_list(self.parse_raw_braced()?);
                Ok(MValue::Nums(nums))
            }
            "RGBA" => {
                let nums = parse_f32_list(self.parse_raw_braced()?);
                let clamp_u8 = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                Ok(MValue::Rgba([
                    clamp_u8(nums.first().copied().unwrap_or(255.0)),
                    clamp_u8(nums.get(1).copied().unwrap_or(255.0)),
                    clamp_u8(nums.get(2).copied().unwrap_or(255.0)),
                    clamp_u8(nums.get(3).copied().unwrap_or(255.0)),
                ]))
            }
            _ => {
                if self.peek() == Some(b'{') {
                    let raw = self.parse_raw_braced()?.trim().to_string();
                    Ok(MValue::Raw(raw))
                } else {
                    Ok(MValue::Raw(ty.to_string()))
                }
            }
        }
    }
}

fn parse_f32_list(s: &str) -> Vec<f32> {
    s.split_whitespace()
        .filter_map(|tok| tok.parse::<f32>().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_synthetic_mproject_tree() {
        let src = r#"
Project {
    name string {"DemoProject"}
    children [1] {
        RootWindow {
            name string {"MapRoot"}
            children [1] {
                ScrollWindow {
                    name string {"Scroll"}
                    geometry rectangle {0 0 640 440}
                    interpolate_ratio digit {0.07}
                    children [1] {
                        Composite {
                            name string {"HomeTile"}
                            can_focus digit {1}
                            geometry rectangle {560 400 96 40}
                            tooltip_key string {"HomeTip"}
                            children [2] {
                                TextFace {
                                    name string {"label"}
                                    text_color RGBA {77 77 77 255}
                                    key string {"HomeLabel"}
                                    scale_x digit {0.7}
                                    scale_y digit {0.65}
                                }
                                ModelFace {
                                    name string {"bg"}
                                    geometry rectangle {-8 -36 105 86}
                                    model_set_path string {"image/map/home.mdl"}
                                    model_rotate vector3 {15 30 0}
                                    view_angle digit {7.3}
                                    camera_trans [3] {
                                        digit {0}
                                        digit {7.2}
                                        digit {14}
                                    }
                                    l0_amb RGBA {170 64 17 255}
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
"#;
        let proj = MProject::parse(src).unwrap();
        assert_eq!(proj.name(), "DemoProject");
        let root = proj.find_root("MapRoot").unwrap();
        let scroll = root.find_child("Scroll").unwrap();
        assert!((scroll.interpolate_ratio().unwrap() - 0.07).abs() < 1e-5);
        let tile = scroll.find_child("HomeTile").unwrap();
        assert!(tile.can_focus());
        assert_eq!(tile.tooltip_key(), Some("HomeTip"));
        let bg = tile.find_child("bg").unwrap().model_face().unwrap();
        assert_eq!(bg.model_set_path, "image/map/home.mdl");
        assert_eq!(bg.camera_trans, [0.0, 7.2, 14.0]);
        assert!((bg.l0_amb[0] - 170.0 / 255.0).abs() < 0.01);
    }
}
