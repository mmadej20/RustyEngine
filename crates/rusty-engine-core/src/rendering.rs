use crate::hardware::{MetricFormatter, MetricHistoryStore};
use crate::models::{
    AlertKind, AlertStatus, AppConfig, HardwareSnapshot, LayoutTemplate, MetricCatalog, MetricType,
    OledDeviceSpec, PixelIconType, ScreenConfig, SparklineStyle, TemperatureUnit,
};

#[derive(Debug, Clone)]
pub struct PixelCanvas {
    pixels: Vec<bool>,
    pub width: usize,
    pub height: usize,
    pub offset_x: i32,
    pub offset_y: i32,
}

impl PixelCanvas {
    pub fn new(width: usize, height: usize) -> Self {
        assert!(width > 0 && height > 0, "OLED dimensions must be positive");
        Self {
            pixels: vec![false; width * height],
            width,
            height,
            offset_x: 0,
            offset_y: 0,
        }
    }

    pub fn clear(&mut self, value: bool) {
        self.pixels.fill(value);
    }

    pub fn set_pixel(&mut self, x: i32, y: i32, on: bool) {
        let px = x + self.offset_x;
        let py = y + self.offset_y;
        if px >= 0 && py >= 0 && (px as usize) < self.width && (py as usize) < self.height {
            self.pixels[py as usize * self.width + px as usize] = on;
        }
    }

    pub fn get_pixel_raw(&self, x: usize, y: usize) -> bool {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x]
        } else {
            false
        }
    }

    pub fn invert(&mut self) {
        for p in &mut self.pixels {
            *p = !*p;
        }
    }

    pub fn draw_h_line(&mut self, x: i32, y: i32, length: i32, on: bool) {
        for i in 0..length {
            self.set_pixel(x + i, y, on);
        }
    }

    pub fn draw_dotted_h_line(&mut self, x: i32, y: i32, length: i32, on: bool) {
        let mut i = 0;
        while i < length {
            self.set_pixel(x + i, y, on);
            i += 2;
        }
    }

    pub fn draw_v_line(&mut self, x: i32, y: i32, length: i32, on: bool) {
        for i in 0..length {
            self.set_pixel(x, y + i, on);
        }
    }

    pub fn draw_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.draw_h_line(x, y, w, on);
        self.draw_h_line(x, y + h - 1, w, on);
        self.draw_v_line(x, y, h, on);
        self.draw_v_line(x + w - 1, y, h, on);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, on: bool) {
        for row in 0..h {
            for col in 0..w {
                self.set_pixel(x + col, y + row, on);
            }
        }
    }

    pub fn draw_line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, on: bool) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;

        loop {
            self.set_pixel(x0, y0, on);
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
        }
    }

    pub fn draw_progress_bar(&mut self, x: i32, y: i32, width: i32, height: i32, percent: f64) {
        if width < 4 || height < 3 {
            return;
        }
        self.draw_rect(x, y, width, height, true);

        let clamped = percent.clamp(0.0, 100.0);
        let inner_w = width - 2;
        let inner_h = height - 2;
        let fill_w = (f64::from(inner_w) * clamped / 100.0).round() as i32;
        if fill_w > 0 && inner_h > 0 {
            self.fill_rect(x + 1, y + 1, fill_w, inner_h, true);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_sparkline(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        samples: &[f64],
        style: SparklineStyle,
        fixed_max: Option<f64>,
    ) {
        if width < 6 || height < 6 {
            return;
        }
        self.draw_rect(x, y, width, height, true);
        if samples.is_empty() {
            return;
        }

        let inner_x = x + 1;
        let inner_y = y + 1;
        let inner_w = (width - 2) as usize;
        let inner_h = height - 2;

        let sample_max = samples.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let sample_min = samples.iter().copied().fold(f64::INFINITY, f64::min);

        let mut max_val = fixed_max.unwrap_or_else(|| (sample_max * 1.25).max(1.0));
        let min_val = if fixed_max.is_some() {
            0.0
        } else {
            sample_min.min(0.0)
        };
        if (max_val - min_val).abs() < 0.001 {
            max_val = min_val + 1.0;
        }

        let count = samples.len().min(inner_w);
        let start_index = samples.len() - count;

        if style == SparklineStyle::Bars {
            let bar_width = if count > 0 {
                (inner_w / samples.len().clamp(1, 30)).max(1)
            } else {
                1
            };
            let max_bars = (inner_w / (bar_width + 1)).max(1);
            let bar_count = samples.len().min(max_bars);
            let bar_start = samples.len() - bar_count;

            for i in 0..bar_count {
                let norm =
                    ((samples[bar_start + i] - min_val) / (max_val - min_val)).clamp(0.0, 1.0);
                let bar_h = (norm * f64::from(inner_h)).round() as i32;
                let bx = inner_x + inner_w as i32 - ((bar_count - i) * (bar_width + 1)) as i32;
                if bar_h > 0 {
                    self.fill_rect(bx, inner_y + inner_h - bar_h, bar_width as i32, bar_h, true);
                }
            }
            return;
        }

        let inner_bottom = inner_y + inner_h - 1;

        if count == 1 {
            let norm = ((samples[start_index] - min_val) / (max_val - min_val)).clamp(0.0, 1.0);
            let py = inner_bottom - (norm * f64::from(inner_h - 1)).round() as i32;
            if style == SparklineStyle::FilledArea {
                self.fill_rect(inner_x, py, inner_w as i32, inner_bottom - py + 1, true);
            } else {
                self.draw_h_line(inner_x, py, inner_w as i32, true);
            }
            return;
        }

        let mut prev: Option<(i32, i32)> = None;
        for i in 0..count {
            let norm = ((samples[start_index + i] - min_val) / (max_val - min_val)).clamp(0.0, 1.0);
            let px =
                inner_x + (i as f64 * (inner_w - 1) as f64 / (count - 1) as f64).round() as i32;
            let py = inner_bottom - (norm * f64::from(inner_h - 1)).round() as i32;

            if style == SparklineStyle::FilledArea {
                if let Some((prev_x, prev_y)) = prev
                    && px > prev_x
                {
                    let span = f64::from(px - prev_x);
                    for col in prev_x..=px {
                        let t = f64::from(col - prev_x) / span;
                        let interp_y =
                            (f64::from(prev_y) + t * f64::from(py - prev_y)).round() as i32;
                        self.draw_v_line(col, interp_y, inner_bottom - interp_y + 1, true);
                    }
                } else {
                    self.draw_v_line(px, py, inner_bottom - py + 1, true);
                }
            } else if let Some((prev_x, prev_y)) = prev {
                self.draw_line(prev_x, prev_y, px, py, true);
            } else {
                self.set_pixel(px, py, true);
            }

            prev = Some((px, py));
        }
    }

    /// Packs the 1-bit canvas into SteelSeries GameSense format (row-major, MSB-first).
    pub fn to_gamesense_bytes(&self) -> Vec<u8> {
        let total = self.width * self.height;
        let mut bytes = vec![0u8; total.div_ceil(8)];
        for (i, &on) in self.pixels.iter().enumerate() {
            if on {
                bytes[i >> 3] |= 0x80 >> (i & 7);
            }
        }
        bytes
    }

    /// Converts canvas to RGBA8888 pixels for egui / image preview.
    pub fn to_rgba8(&self, on_rgba: [u8; 4], off_rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 4);
        for &on in &self.pixels {
            out.extend_from_slice(if on { &on_rgba } else { &off_rgba });
        }
        out
    }
}

pub struct PixelFont5x7;

impl PixelFont5x7 {
    pub const GLYPH_WIDTH: i32 = 5;
    pub const GLYPH_HEIGHT: i32 = 7;

    fn glyph(c: char) -> [u8; 7] {
        match Self::normalize_char(c) {
            ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
            '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
            '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
            '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
            '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
            '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
            '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
            ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
            '*' => [0x00, 0x04, 0x15, 0x0E, 0x15, 0x04, 0x00],
            '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
            ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
            '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
            '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
            '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
            ':' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00],
            ';' => [0x00, 0x04, 0x04, 0x00, 0x04, 0x04, 0x08],
            '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
            '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
            '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
            '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
            '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
            '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
            ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
            '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
            '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            '°' => [0x06, 0x09, 0x09, 0x06, 0x00, 0x00, 0x00],
            '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
            '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
            '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
            '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
            '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
            '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
            '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
            '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
            '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
            '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
            'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
            'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
            'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
            'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
            'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
            'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
            'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
            'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
            'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
            'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
            'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
            'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
            'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
            'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
            'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
            'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
            'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
            'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
            'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
            'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
            'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
            'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
            'c' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E],
            'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
            'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
            'f' => [0x06, 0x09, 0x08, 0x1C, 0x08, 0x08, 0x08],
            'g' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x0E],
            'h' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11],
            'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
            'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
            'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
            'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x11, 0x11],
            'n' => [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11],
            'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
            'p' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x10, 0x10],
            'q' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x01, 0x01],
            'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
            's' => [0x00, 0x00, 0x0E, 0x10, 0x0E, 0x01, 0x1E],
            't' => [0x08, 0x08, 0x1C, 0x08, 0x08, 0x09, 0x06],
            'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
            'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
            'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
            'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
            'y' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x0E],
            'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
            _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        }
    }

    pub fn measure_width(text: &str, scale: i32, spacing: i32) -> i32 {
        let len = text.chars().count() as i32;
        if len == 0 {
            return 0;
        }
        len * (Self::GLYPH_WIDTH * scale) + (len - 1) * (spacing * scale)
    }

    pub fn draw_text(
        canvas: &mut PixelCanvas,
        x: i32,
        y: i32,
        text: &str,
        scale: i32,
        spacing: i32,
        on: bool,
    ) {
        let mut cursor_x = x;
        let step = (Self::GLYPH_WIDTH + spacing) * scale;
        for ch in text.chars() {
            let rows = Self::glyph(ch);
            for (row, &bits) in rows.iter().enumerate() {
                for col in 0..Self::GLYPH_WIDTH {
                    if (bits & (1 << (Self::GLYPH_WIDTH - 1 - col))) != 0 {
                        if scale == 1 {
                            canvas.set_pixel(cursor_x + col, y + row as i32, on);
                        } else {
                            canvas.fill_rect(
                                cursor_x + col * scale,
                                y + row as i32 * scale,
                                scale,
                                scale,
                                on,
                            );
                        }
                    }
                }
            }
            cursor_x += step;
        }
    }

    pub fn draw_text_centered(
        canvas: &mut PixelCanvas,
        center_x: i32,
        y: i32,
        text: &str,
        scale: i32,
    ) {
        let w = Self::measure_width(text, scale, 1);
        Self::draw_text(canvas, center_x - w / 2, y, text, scale, 1, true);
    }

    pub fn draw_text_right_aligned(canvas: &mut PixelCanvas, right_x: i32, y: i32, text: &str) {
        let w = Self::measure_width(text, 1, 1);
        Self::draw_text(canvas, right_x - w, y, text, 1, 1, true);
    }

    fn normalize_char(c: char) -> char {
        match c {
            'ą' => 'a',
            'Ą' => 'A',
            'ć' => 'c',
            'Ć' => 'C',
            'ę' => 'e',
            'Ę' => 'E',
            'ł' => 'l',
            'Ł' => 'L',
            'ń' => 'n',
            'Ń' => 'N',
            'ó' => 'o',
            'Ó' => 'O',
            'ś' => 's',
            'Ś' => 'S',
            'ź' | 'ż' => 'z',
            'Ź' | 'Ż' => 'Z',
            _ => c,
        }
    }
}

pub struct PixelIcons;

impl PixelIcons {
    pub const ICON_SIZE: i32 = 7;

    fn rows(icon: PixelIconType) -> Option<[u8; 7]> {
        Some(match icon {
            PixelIconType::None => return None,
            PixelIconType::Cpu => [
                0b0101010, 0b0111110, 0b1100011, 0b0101010, 0b1100011, 0b0111110, 0b0101010,
            ],
            PixelIconType::Gpu => [
                0b1111111, 0b1001001, 0b1010101, 0b1001001, 0b1111111, 0b0010100, 0b0010100,
            ],
            PixelIconType::Ram => [
                0b1111111, 0b1010101, 0b1010101, 0b1111111, 0b0101010, 0b0101010, 0b0000000,
            ],
            PixelIconType::Thermometer => [
                0b0011000, 0b0010100, 0b0010100, 0b0011100, 0b0111110, 0b0111110, 0b0011100,
            ],
            PixelIconType::NetworkDown => [
                0b0001000, 0b0001000, 0b0001000, 0b1001001, 0b0101010, 0b0011100, 0b0001000,
            ],
            PixelIconType::NetworkUp => [
                0b0001000, 0b0011100, 0b0101010, 0b1001001, 0b0001000, 0b0001000, 0b0001000,
            ],
            PixelIconType::Storage => [
                0b0111110, 0b1000001, 0b1000001, 0b1111111, 0b1010001, 0b1000001, 0b0111110,
            ],
            PixelIconType::Fan => [
                0b0110000, 0b0110011, 0b0001011, 0b0011100, 0b1101000, 0b1100110, 0b0000110,
            ],
            PixelIconType::Clock => [
                0b0011100, 0b0100010, 0b1001001, 0b1001101, 0b1000001, 0b0100010, 0b0011100,
            ],
            PixelIconType::Battery => [
                0b0011100, 0b0111110, 0b0100010, 0b0111110, 0b0111110, 0b0111110, 0b0111110,
            ],
            PixelIconType::Alert => [
                0b0001000, 0b0010100, 0b0011100, 0b0101010, 0b0101010, 0b1000001, 0b1111111,
            ],
            PixelIconType::Power | PixelIconType::Charging => [
                0b0001100, 0b0011000, 0b0111110, 0b0001100, 0b0011000, 0b0110000, 0b0100000,
            ],
            PixelIconType::Headset => [
                0b0011100, 0b0100010, 0b1000001, 0b1100011, 0b1100011, 0b1100011, 0b0000000,
            ],
            PixelIconType::Mouse => [
                0b0011100, 0b0101010, 0b0101010, 0b0111110, 0b0100010, 0b0100010, 0b0011100,
            ],
            PixelIconType::Keyboard => [
                0b0000000, 0b1111111, 0b1010101, 0b1111111, 0b1011101, 0b1111111, 0b0000000,
            ],
            PixelIconType::Controller => [
                0b0000000, 0b0111110, 0b1101011, 0b1011101, 0b1101011, 0b1100011, 0b0000000,
            ],
        })
    }

    pub fn draw(canvas: &mut PixelCanvas, x: i32, y: i32, icon: PixelIconType, on: bool) {
        let Some(rows) = Self::rows(icon) else {
            return;
        };
        for (row, &bits) in rows.iter().enumerate() {
            for col in 0..Self::ICON_SIZE {
                if (bits & (1 << (Self::ICON_SIZE - 1 - col))) != 0 {
                    canvas.set_pixel(x + col, y + row as i32, on);
                }
            }
        }
    }
}

#[derive(Default)]
pub struct OledRenderer;

impl OledRenderer {
    #[allow(clippy::too_many_arguments)]
    pub fn render_screen(
        &self,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        history: &MetricHistoryStore,
        config: &AppConfig,
        device_spec: OledDeviceSpec,
        alert: &AlertStatus,
        alert_flash_phase: bool,
        pixel_shift_x: i32,
        pixel_shift_y: i32,
    ) -> PixelCanvas {
        let mut canvas = PixelCanvas::new(device_spec.width, device_spec.height);
        canvas.offset_x = pixel_shift_x;
        canvas.offset_y = pixel_shift_y;

        if alert.is_active && config.temperature_alert.override_active_screen {
            Self::render_alert_screen(&mut canvas, alert, config.temperature_unit);
            if config.temperature_alert.flash_invert && alert_flash_phase {
                canvas.invert();
            }
            return canvas;
        }

        match screen.layout {
            LayoutTemplate::TwoLines => {
                Self::render_two_lines(&mut canvas, screen, snapshot, config)
            }
            LayoutTemplate::ThreeLines => {
                Self::render_three_lines(&mut canvas, screen, snapshot, config)
            }
            LayoutTemplate::Grid2x2 => Self::render_grid_2x2(&mut canvas, screen, snapshot, config),
            LayoutTemplate::ProgressBars => {
                Self::render_progress_bars(&mut canvas, screen, snapshot, config)
            }
            LayoutTemplate::Sparkline => {
                Self::render_sparkline(&mut canvas, screen, snapshot, history, config)
            }
            LayoutTemplate::HeroSingle => {
                Self::render_hero_single(&mut canvas, screen, snapshot, config)
            }
        }

        if alert.is_active && !config.temperature_alert.override_active_screen {
            let w = canvas.width as i32;
            canvas.fill_rect(w - 9, 0, 9, 9, false);
            PixelIcons::draw(&mut canvas, w - 8, 1, PixelIconType::Alert, true);
        }

        let should_invert = screen.invert_colors
            || (alert.is_active && config.temperature_alert.flash_invert && alert_flash_phase);
        if should_invert {
            canvas.invert();
        }

        canvas
    }

    pub fn render_text_fallback(
        &self,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
        alert: &AlertStatus,
    ) -> (String, String) {
        if alert.is_active && config.temperature_alert.override_active_screen {
            return (alert.title.clone(), alert.detail.clone());
        }

        let format_slot = |idx: usize| -> String {
            let Some(slot) = screen.slots.get(idx) else {
                return String::new();
            };
            if slot.primary_metric == MetricType::None {
                return String::new();
            }
            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            let label = slot.effective_label();
            let mut part = if label.is_empty() {
                primary.text
            } else {
                format!("{label}: {}", primary.text)
            };
            if slot.secondary_metric != MetricType::None {
                let sec = MetricFormatter::resolve(
                    snapshot,
                    slot.secondary_metric,
                    config,
                    slot.custom_sensor_id.as_deref(),
                    slot.decimal_places,
                    false,
                );
                part.push(' ');
                part.push_str(&sec.text);
            }
            part
        };

        (format_slot(0), format_slot(1))
    }

    pub fn render_text_preview(
        &self,
        device_spec: OledDeviceSpec,
        line1: &str,
        line2: &str,
    ) -> PixelCanvas {
        let mut canvas = PixelCanvas::new(device_spec.width, device_spec.height);
        let longer = if line1.len() > line2.len() {
            line1
        } else {
            line2
        };
        let x = (canvas.width as i32 - 2 - PixelFont5x7::measure_width(longer, 1, 1)).clamp(2, 20);
        let h = canvas.height as i32;
        PixelFont5x7::draw_text(&mut canvas, x, h / 2 - 9, line1, 1, 1, true);
        PixelFont5x7::draw_text(&mut canvas, x, h / 2 + 2, line2, 1, 1, true);
        canvas
    }

    pub fn format_alert_detail(alert: &AlertStatus, unit: TemperatureUnit) -> String {
        if alert.kind == AlertKind::LowBattery {
            return alert.detail.clone();
        }
        if unit == TemperatureUnit::Fahrenheit {
            let temp_f = alert.current_temp_c * 9.0 / 5.0 + 32.0;
            let thr_f = alert.threshold_c * 9.0 / 5.0 + 32.0;
            return format!("{temp_f:.0}°F (>{thr_f:.0}°F)");
        }

        // Only replace 'C' directly preceded by a digit (so "CPU" stays "CPU").
        let mut out = String::with_capacity(alert.detail.len() + 4);
        let mut prev_digit = false;
        for ch in alert.detail.chars() {
            if ch == 'C' && prev_digit {
                out.push_str("°C");
            } else {
                out.push(ch);
            }
            prev_digit = ch.is_ascii_digit();
        }
        out
    }

    fn render_alert_screen(canvas: &mut PixelCanvas, alert: &AlertStatus, unit: TemperatureUnit) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        canvas.draw_rect(0, 0, w, h, true);
        canvas.draw_rect(1, 1, w - 2, h - 2, true);

        PixelIcons::draw(canvas, 6, 5, PixelIconType::Alert, true);
        PixelIcons::draw(canvas, w - 13, 5, PixelIconType::Alert, true);
        PixelFont5x7::draw_text_centered(canvas, w / 2, 5, &alert.title, 1);

        canvas.draw_h_line(4, 15, w - 8, true);

        let detail = Self::format_alert_detail(alert, unit);
        let scale = if PixelFont5x7::measure_width(&detail, 2, 1) <= w - 10 {
            2
        } else {
            1
        };
        let detail_y = if scale == 2 { 19 } else { 23 };
        PixelFont5x7::draw_text_centered(canvas, w / 2, detail_y, &detail, scale);
    }

    fn render_two_lines(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let w = canvas.width as i32;
        let row_height = canvas.height as i32 / 2;

        for i in 0..2 {
            let Some(slot) = screen.slots.get(i) else {
                break;
            };
            if slot.primary_metric == MetricType::None {
                continue;
            }

            let top = i as i32 * row_height;
            let draw_bar = slot.show_progress_bar;
            let text_y = if draw_bar {
                top + 2
            } else {
                top + (row_height - PixelFont5x7::GLYPH_HEIGHT) / 2
            };

            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            let mut x = 2;

            if screen.show_icons && slot.show_icon {
                let icon = MetricCatalog::icon(slot.primary_metric);
                if icon != PixelIconType::None {
                    PixelIcons::draw(canvas, x, text_y, icon, true);
                    x += PixelIcons::ICON_SIZE + 3;
                }
            }

            let label = slot.effective_label();
            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, x, text_y, &label, 1, 1, true);
                x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
            }

            if slot.secondary_metric != MetricType::None {
                let sec = MetricFormatter::resolve(
                    snapshot,
                    slot.secondary_metric,
                    config,
                    slot.custom_sensor_id.as_deref(),
                    slot.decimal_places,
                    false,
                );
                PixelFont5x7::draw_text(canvas, x, text_y, &primary.text, 1, 1, true);
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &sec.text);
            } else {
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &primary.text);
            }

            if draw_bar && let Some(pct) = primary.progress_percent {
                let bar_y = top + row_height - 7;
                canvas.draw_progress_bar(2, bar_y, w - 4, 5, pct);
            }
        }

        if screen.show_dividers {
            canvas.draw_dotted_h_line(2, row_height, w - 4, true);
        }
    }

    fn render_three_lines(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let row_height = h / 3;
        let top_padding = ((h - row_height * 3) / 2).max(0);

        for i in 0..3 {
            let Some(slot) = screen.slots.get(i) else {
                break;
            };
            if slot.primary_metric == MetricType::None {
                continue;
            }

            let top = top_padding + i as i32 * row_height;
            let text_y = top + ((row_height - PixelFont5x7::GLYPH_HEIGHT) / 2).max(1);
            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                true,
            );
            let mut x = 2;

            if screen.show_icons && slot.show_icon {
                let icon = MetricCatalog::icon(slot.primary_metric);
                if icon != PixelIconType::None {
                    PixelIcons::draw(canvas, x, text_y, icon, true);
                    x += PixelIcons::ICON_SIZE + 3;
                }
            }

            let label = slot.effective_label();
            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, x, text_y, &label, 1, 1, true);
                x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
            }

            if slot.secondary_metric != MetricType::None {
                let sec = MetricFormatter::resolve(
                    snapshot,
                    slot.secondary_metric,
                    config,
                    slot.custom_sensor_id.as_deref(),
                    slot.decimal_places,
                    true,
                );
                PixelFont5x7::draw_text(canvas, x, text_y, &primary.text, 1, 1, true);
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &sec.text);
            } else {
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &primary.text);
            }

            if screen.show_dividers && i < 2 {
                canvas.draw_dotted_h_line(2, top + row_height, w - 4, true);
            }
        }
    }

    fn render_grid_2x2(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let half_w = w / 2;
        let half_h = h / 2;

        if screen.show_dividers {
            canvas.draw_v_line(half_w, 1, h - 2, true);
            canvas.draw_h_line(1, half_h, w - 2, true);
        }

        for i in 0..4 {
            let Some(slot) = screen.slots.get(i) else {
                break;
            };
            if slot.primary_metric == MetricType::None {
                continue;
            }

            let col = i % 2;
            let row = i / 2;
            let cell_x = if col == 0 { 1 } else { half_w + 2 };
            let cell_w = if col == 0 { half_w - 2 } else { w - half_w - 3 };
            let cell_y = if row == 0 { 1 } else { half_h + 2 };
            let cell_h = if row == 0 { half_h - 2 } else { h - half_h - 3 };

            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                true,
            );
            let label = slot.effective_label();
            let text_y = cell_y + (cell_h - PixelFont5x7::GLYPH_HEIGHT) / 2;

            if !label.is_empty() {
                let short: String = label.chars().take(3).collect();
                PixelFont5x7::draw_text(canvas, cell_x + 1, text_y, &short, 1, 1, true);
            }

            PixelFont5x7::draw_text_right_aligned(
                canvas,
                cell_x + cell_w - 1,
                text_y,
                &primary.text,
            );
        }
    }

    fn render_progress_bars(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let active: Vec<_> = screen
            .slots
            .iter()
            .take(3)
            .filter(|s| s.primary_metric != MetricType::None)
            .collect();
        if active.is_empty() {
            return;
        }

        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let row_height = h / active.len() as i32;
        let top_padding = ((h - row_height * active.len() as i32) / 2).max(0);

        for (i, slot) in active.iter().enumerate() {
            let top = top_padding + i as i32 * row_height;
            let text_y = top + ((row_height - PixelFont5x7::GLYPH_HEIGHT) / 2).max(1);
            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                true,
            );
            let label: String = slot.effective_label().chars().take(4).collect();
            let mut x = 2;

            if screen.show_icons && slot.show_icon {
                let icon = MetricCatalog::icon(slot.primary_metric);
                if icon != PixelIconType::None {
                    PixelIcons::draw(canvas, x, text_y, icon, true);
                    x += PixelIcons::ICON_SIZE + 2;
                }
            }

            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, x, text_y, &label, 1, 1, true);
                x += 24;
            }

            let value_width = (PixelFont5x7::measure_width(&primary.text, 1, 1) + 3).max(26);
            let bar_width = (w - x - value_width - 2).max(16);
            let bar_height = (row_height - 4).clamp(5, 8);
            let bar_y = top + (row_height - bar_height) / 2;

            canvas.draw_progress_bar(
                x,
                bar_y,
                bar_width,
                bar_height,
                primary.progress_percent.unwrap_or(0.0),
            );
            PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &primary.text);
        }
    }

    fn render_sparkline(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        history: &MetricHistoryStore,
        config: &AppConfig,
    ) {
        let Some(slot) = screen.slots.first() else {
            return;
        };
        if slot.primary_metric == MetricType::None {
            return;
        }

        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let primary = MetricFormatter::resolve(
            snapshot,
            slot.primary_metric,
            config,
            slot.custom_sensor_id.as_deref(),
            slot.decimal_places,
            false,
        );
        let mut x = 2;
        let header_y = 1;

        if screen.show_icons && slot.show_icon {
            let icon = MetricCatalog::icon(slot.primary_metric);
            if icon != PixelIconType::None {
                PixelIcons::draw(canvas, x, header_y, icon, true);
                x += PixelIcons::ICON_SIZE + 3;
            }
        }

        let label = slot.effective_label();
        if !label.is_empty() {
            PixelFont5x7::draw_text(canvas, x, header_y, &label, 1, 1, true);
            x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
        }

        PixelFont5x7::draw_text(canvas, x, header_y, &primary.text, 1, 1, true);

        if slot.secondary_metric != MetricType::None {
            let sec = MetricFormatter::resolve(
                snapshot,
                slot.secondary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            PixelFont5x7::draw_text_right_aligned(canvas, w - 2, header_y, &sec.text);
        }

        let key =
            MetricFormatter::history_key(slot.primary_metric, slot.custom_sensor_id.as_deref());
        let samples = history.get_samples(&key);

        let mut graph_max = MetricFormatter::graph_maximum(
            snapshot,
            slot.primary_metric,
            config,
            slot.custom_sensor_id.as_deref(),
        );
        if let Some(gm) = graph_max
            && !samples.is_empty()
        {
            let max_sample = samples.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            graph_max = Some(gm.max(max_sample));
        }

        let graph_y = 10;
        let graph_h = h - graph_y - 1;
        canvas.draw_sparkline(
            1,
            graph_y,
            w - 2,
            graph_h,
            &samples,
            slot.sparkline_style,
            graph_max,
        );
    }

    fn render_hero_single(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let Some(slot) = screen.slots.first() else {
            return;
        };
        if slot.primary_metric == MetricType::None {
            return;
        }

        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let primary = MetricFormatter::resolve(
            snapshot,
            slot.primary_metric,
            config,
            slot.custom_sensor_id.as_deref(),
            slot.decimal_places,
            false,
        );
        let has_secondary = slot.secondary_metric != MetricType::None;
        let label = slot.effective_label();
        let has_label = !label.is_empty();
        let has_bar = slot.show_progress_bar && primary.progress_percent.is_some();

        let main_scale = if PixelFont5x7::measure_width(&primary.text, 2, 1) <= w - 6 {
            2
        } else {
            1
        };
        let main_height = PixelFont5x7::GLYPH_HEIGHT * main_scale;
        let has_footer = has_secondary || has_bar || has_label;
        let main_y = if has_footer { 4 } else { (h - main_height) / 2 };

        PixelFont5x7::draw_text_centered(canvas, w / 2, main_y, &primary.text, main_scale);

        if screen.show_dividers && has_footer {
            canvas.draw_dotted_h_line(8, main_y + main_height + 3, w - 16, true);
        }

        let footer_y = h - 9;

        if has_bar {
            let pct = primary.progress_percent.unwrap_or(0.0);
            if has_label {
                PixelFont5x7::draw_text(canvas, 3, footer_y, &label, 1, 1, true);
                let bar_x = PixelFont5x7::measure_width(&label, 1, 1) + 7;
                canvas.draw_progress_bar(bar_x, footer_y + 1, w - bar_x - 3, 5, pct);
            } else {
                canvas.draw_progress_bar(6, footer_y + 1, w - 12, 5, pct);
            }
        } else if has_secondary {
            let sec = MetricFormatter::resolve(
                snapshot,
                slot.secondary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            let footer_text = if has_label {
                format!("{label}  {}", sec.text)
            } else {
                sec.text
            };
            PixelFont5x7::draw_text_centered(canvas, w / 2, footer_y, &footer_text, 1);
        } else if has_label {
            PixelFont5x7::draw_text_centered(canvas, w / 2, footer_y, &label, 1);
        }
    }
}
