use crate::hardware::{FormattedMetric, MetricFormatter, MetricHistoryStore};
use crate::localization::AppLanguage;
use crate::models::{
    AlertKind, AlertStatus, AppConfig, HardwareSnapshot, LayoutTemplate, MetricCatalog, MetricType,
    OledDeviceSpec, PixelIconType, ScreenConfig, SparklineStyle, TemperatureUnit, WidgetSlotConfig,
};

#[derive(Debug, Clone)]
pub struct PixelCanvas {
    pixels: Vec<bool>,
    pub width: usize,
    pub height: usize,
    pub offset_x: i32,
    pub offset_y: i32,
    /// Left, top, right and bottom of every text, to find the ones that overlap.
    #[cfg(test)]
    texts: Vec<(String, [i32; 4])>,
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
            #[cfg(test)]
            texts: Vec::new(),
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
            'Ä' => [0x0A, 0x00, 0x0E, 0x11, 0x1F, 0x11, 0x11],
            'Ö' | 'ö' => [0x0A, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
            'Ü' => [0x0A, 0x00, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'ä' => [0x0A, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
            'ü' => [0x0A, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
            'ß' => [0x0C, 0x12, 0x12, 0x16, 0x11, 0x11, 0x16],
            'Б' => [0x1F, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x1E],
            'Г' => [0x1F, 0x10, 0x10, 0x10, 0x10, 0x10, 0x10],
            'Ґ' => [0x01, 0x1F, 0x10, 0x10, 0x10, 0x10, 0x10],
            'Д' => [0x06, 0x0A, 0x0A, 0x0A, 0x0A, 0x1F, 0x11],
            'Ж' => [0x15, 0x15, 0x0E, 0x04, 0x0E, 0x15, 0x15],
            'З' => [0x0E, 0x11, 0x01, 0x06, 0x01, 0x11, 0x0E],
            'И' => [0x11, 0x11, 0x13, 0x15, 0x19, 0x11, 0x11],
            'Й' | 'й' => [0x0A, 0x04, 0x11, 0x13, 0x15, 0x19, 0x11],
            'Л' => [0x07, 0x09, 0x09, 0x09, 0x09, 0x09, 0x11],
            'П' => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x11],
            'У' => [0x11, 0x11, 0x11, 0x0F, 0x01, 0x11, 0x0E],
            'Ф' => [0x04, 0x0E, 0x15, 0x15, 0x15, 0x0E, 0x04],
            'Ц' => [0x12, 0x12, 0x12, 0x12, 0x12, 0x1F, 0x01],
            'Ч' => [0x11, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x01],
            'Ш' => [0x15, 0x15, 0x15, 0x15, 0x15, 0x15, 0x1F],
            'Щ' => [0x15, 0x15, 0x15, 0x15, 0x15, 0x1F, 0x01],
            'Ь' => [0x10, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x1E],
            'Ю' => [0x12, 0x15, 0x15, 0x1D, 0x15, 0x15, 0x12],
            'Я' => [0x0F, 0x11, 0x11, 0x0F, 0x05, 0x09, 0x11],
            'Є' => [0x0E, 0x11, 0x10, 0x1C, 0x10, 0x11, 0x0E],
            'Ї' => [0x0A, 0x00, 0x0E, 0x04, 0x04, 0x04, 0x0E],
            'б' => [0x03, 0x0C, 0x10, 0x1E, 0x11, 0x11, 0x0E],
            'в' => [0x00, 0x00, 0x1E, 0x11, 0x1E, 0x11, 0x1E],
            'г' => [0x00, 0x00, 0x1F, 0x10, 0x10, 0x10, 0x10],
            'ґ' => [0x00, 0x01, 0x1F, 0x10, 0x10, 0x10, 0x10],
            'д' => [0x00, 0x00, 0x06, 0x0A, 0x0A, 0x1F, 0x11],
            'ж' => [0x00, 0x00, 0x15, 0x15, 0x0E, 0x15, 0x15],
            'з' => [0x00, 0x00, 0x1E, 0x01, 0x06, 0x01, 0x1E],
            'и' => [0x00, 0x00, 0x11, 0x13, 0x15, 0x19, 0x11],
            'к' => [0x00, 0x00, 0x12, 0x14, 0x18, 0x14, 0x12],
            'л' => [0x00, 0x00, 0x07, 0x09, 0x09, 0x09, 0x11],
            'м' => [0x00, 0x00, 0x11, 0x1B, 0x15, 0x11, 0x11],
            'н' => [0x00, 0x00, 0x11, 0x11, 0x1F, 0x11, 0x11],
            'п' => [0x00, 0x00, 0x1F, 0x11, 0x11, 0x11, 0x11],
            'т' => [0x00, 0x00, 0x1F, 0x04, 0x04, 0x04, 0x04],
            'ф' => [0x00, 0x00, 0x0E, 0x15, 0x15, 0x0E, 0x04],
            'ц' => [0x00, 0x00, 0x12, 0x12, 0x12, 0x1F, 0x01],
            'ч' => [0x00, 0x00, 0x11, 0x11, 0x0F, 0x01, 0x01],
            'ш' => [0x00, 0x00, 0x15, 0x15, 0x15, 0x15, 0x1F],
            'щ' => [0x00, 0x00, 0x15, 0x15, 0x15, 0x1F, 0x01],
            'ь' => [0x00, 0x00, 0x10, 0x10, 0x1E, 0x11, 0x1E],
            'ю' => [0x00, 0x00, 0x12, 0x15, 0x1D, 0x15, 0x12],
            'я' => [0x00, 0x00, 0x0F, 0x11, 0x0F, 0x09, 0x11],
            'є' => [0x00, 0x00, 0x0E, 0x10, 0x1C, 0x10, 0x0E],
            'ї' => [0x0A, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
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
        #[cfg(test)]
        if !text.is_empty() {
            let right = x + Self::measure_width(text, scale, spacing);
            let rect = [x, y, right, y + Self::GLYPH_HEIGHT * scale];
            canvas.texts.push((text.to_string(), rect));
        }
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
            // Czech
            'Č' => 'C',
            'Á' => 'A',
            'Ď' => 'D',
            'É' => 'E',
            'Ě' => 'E',
            'Í' => 'I',
            'Ň' => 'N',
            'Ř' => 'R',
            'Š' => 'S',
            'Ť' => 'T',
            'Ú' => 'U',
            'Ů' => 'U',
            'Ý' => 'Y',
            'Ž' => 'Z',
            'č' => 'c',
            'á' => 'a',
            'ď' => 'd',
            'é' => 'e',
            'ě' => 'e',
            'í' => 'i',
            'ň' => 'n',
            'ř' => 'r',
            'š' => 's',
            'ť' => 't',
            'ú' => 'u',
            'ů' => 'u',
            'ý' => 'y',
            'ž' => 'z',
            'ẞ' => 'ß',
            '’' | 'ʼ' => '\'',
            '–' | '—' => '-',
            // Cyrillic letters that look like Latin ones
            'А' => 'A',
            'В' => 'B',
            'Е' => 'E',
            'І' => 'I',
            'К' => 'K',
            'М' => 'M',
            'Н' => 'H',
            'О' => 'O',
            'Р' => 'P',
            'С' => 'C',
            'Т' => 'T',
            'Х' => 'X',
            'а' => 'a',
            'е' => 'e',
            'і' => 'i',
            'о' => 'o',
            'р' => 'p',
            'с' => 'c',
            'у' => 'y',
            'х' => 'x',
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
            // SteelSeries GG draws this text itself, and its font may lack Cyrillic letters.
            let title = if alert.title.chars().any(|c| c > '\u{24F}') {
                alert.kind.title_in(AppLanguage::En)
            } else {
                alert.title.clone()
            };
            let detail = Self::format_alert_detail(alert, config.temperature_unit);
            return (title, detail);
        }

        let format_slot = |idx: usize| -> String {
            let mut rows = screen.slots.iter().take(2).filter(|s| s.enabled);
            let Some(slot) = rows.nth(idx) else {
                return String::new();
            };
            if !slot.is_active() {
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

        // Temperatures in the detail text are written like "92C".
        let mut out = String::with_capacity(alert.detail.len() + 4);
        let mut digits = String::new();
        for ch in alert.detail.chars() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                continue;
            }
            match digits.parse::<f64>() {
                Ok(celsius) if ch == 'C' => {
                    let value = unit.from_celsius(celsius);
                    out.push_str(&format!("{value:.0}{}", unit.symbol()));
                }
                _ => {
                    out.push_str(&digits);
                    out.push(ch);
                }
            }
            digits.clear();
        }
        out.push_str(&digits);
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

    /// Texts of a field that fit into `room` pixels side by side. If there is not enough room,
    /// the values get shorter, then the label does, and at last the second value goes.
    fn fit_texts(
        slot: &WidgetSlotConfig,
        layout: LayoutTemplate,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
        room: i32,
        compact: bool,
    ) -> (String, String, Option<String>) {
        let width = |text: &str| PixelFont5x7::measure_width(text, 1, 1);
        let label_gap = if layout == LayoutTemplate::Grid2x2 {
            2
        } else {
            4
        };
        let label: String = slot
            .effective_label()
            .chars()
            .take(layout.label_chars())
            .collect();
        let second = slot.visible_secondary(layout);
        let values = |compact: bool| {
            let text = |metric: MetricType| {
                MetricFormatter::resolve(
                    snapshot,
                    metric,
                    config,
                    slot.custom_sensor_id.as_deref(),
                    slot.decimal_places,
                    compact,
                )
                .text
            };
            let second = (second != MetricType::None).then(|| text(second));
            (text(slot.primary_metric), second)
        };
        let needed = |(first, second): &(String, Option<String>)| {
            width(first) + second.as_ref().map_or(0, |s| width(s) + 5)
        };

        let mut texts = values(compact);
        if needed(&texts) + width(&label) + label_gap > room {
            texts = values(true);
        }
        if needed(&texts) > room {
            texts.1 = None;
        }
        let free = room - needed(&texts) - label_gap;
        let fitting = ((free + 1) / (PixelFont5x7::GLYPH_WIDTH + 1)).max(0) as usize;
        let label = if label.chars().count() <= fitting {
            label
        } else if fitting >= 3 {
            label.chars().take(fitting).collect()
        } else {
            String::new()
        };
        (label, texts.0, texts.1)
    }

    /// A clock or a speed has no share of anything to show. A missing reading keeps its bar.
    fn has_bar(slot: &WidgetSlotConfig, value: &FormattedMetric) -> bool {
        match slot.primary_metric {
            MetricType::CustomSensor => value.progress_percent.is_some(),
            metric => metric.has_percentage(),
        }
    }

    fn render_two_lines(
        canvas: &mut PixelCanvas,
        screen: &ScreenConfig,
        snapshot: &HardwareSnapshot,
        config: &AppConfig,
    ) {
        let w = canvas.width as i32;
        let row_height = canvas.height as i32 / 2;
        // Fields that are off give their place to the others.
        let rows: Vec<_> = screen.slots.iter().take(2).filter(|s| s.enabled).collect();
        let top_padding = (canvas.height as i32 - row_height * rows.len() as i32) / 2;

        for (i, slot) in rows.iter().enumerate() {
            if !slot.is_active() {
                continue;
            }

            let top = top_padding + i as i32 * row_height;
            let primary = MetricFormatter::resolve(
                snapshot,
                slot.primary_metric,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            let draw_bar = slot.show_progress_bar && Self::has_bar(slot, &primary);
            let text_y = if draw_bar {
                top + 2
            } else {
                top + (row_height - PixelFont5x7::GLYPH_HEIGHT) / 2
            };
            let mut x = 2;

            if screen.show_icons && slot.show_icon {
                let icon = MetricCatalog::icon(slot.primary_metric);
                if icon != PixelIconType::None {
                    PixelIcons::draw(canvas, x, text_y, icon, true);
                    x += PixelIcons::ICON_SIZE + 3;
                }
            }

            let (label, first, second) =
                Self::fit_texts(slot, screen.layout, snapshot, config, w - 2 - x, false);
            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, x, text_y, &label, 1, 1, true);
                x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
            }

            if let Some(second) = second {
                PixelFont5x7::draw_text(canvas, x, text_y, &first, 1, 1, true);
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &second);
            } else {
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &first);
            }

            if draw_bar && let Some(pct) = primary.progress_percent {
                let bar_y = top + row_height - 7;
                canvas.draw_progress_bar(2, bar_y, w - 4, 5, pct);
            }
        }

        if screen.show_dividers && rows.len() == 2 {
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
        // Fields that are off give their place to the others.
        let rows: Vec<_> = screen.slots.iter().take(3).filter(|s| s.enabled).collect();
        let count = rows.len().max(1) as i32;
        let row_height = h / count;
        let top_padding = ((h - row_height * count) / 2).max(0);

        for (i, slot) in rows.iter().enumerate() {
            if !slot.is_active() {
                continue;
            }

            let top = top_padding + i as i32 * row_height;
            let text_y = top + ((row_height - PixelFont5x7::GLYPH_HEIGHT) / 2).max(1);
            let mut x = 2;

            if screen.show_icons && slot.show_icon {
                let icon = MetricCatalog::icon(slot.primary_metric);
                if icon != PixelIconType::None {
                    PixelIcons::draw(canvas, x, text_y, icon, true);
                    x += PixelIcons::ICON_SIZE + 3;
                }
            }

            let (label, first, second) =
                Self::fit_texts(slot, screen.layout, snapshot, config, w - 2 - x, true);
            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, x, text_y, &label, 1, 1, true);
                x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
            }

            if let Some(second) = second {
                PixelFont5x7::draw_text(canvas, x, text_y, &first, 1, 1, true);
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &second);
            } else {
                PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &first);
            }

            if screen.show_dividers && i + 1 < rows.len() {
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
            if !slot.is_active() {
                continue;
            }

            let col = i % 2;
            let row = i / 2;
            let cell_x = if col == 0 { 1 } else { half_w + 2 };
            let cell_w = if col == 0 { half_w - 2 } else { w - half_w - 3 };
            let cell_y = if row == 0 { 1 } else { half_h + 2 };
            let cell_h = if row == 0 { half_h - 2 } else { h - half_h - 3 };

            let text_y = cell_y + (cell_h - PixelFont5x7::GLYPH_HEIGHT) / 2;
            let (label, value, _) =
                Self::fit_texts(slot, screen.layout, snapshot, config, cell_w - 2, true);
            if !label.is_empty() {
                PixelFont5x7::draw_text(canvas, cell_x + 1, text_y, &label, 1, 1, true);
            }
            PixelFont5x7::draw_text_right_aligned(canvas, cell_x + cell_w - 1, text_y, &value);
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
            .filter(|s| s.is_active())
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

            if Self::has_bar(slot, &primary) {
                canvas.draw_progress_bar(
                    x,
                    bar_y,
                    bar_width,
                    bar_height,
                    primary.progress_percent.unwrap_or(0.0),
                );
            }
            PixelFont5x7::draw_text_right_aligned(canvas, w - 2, text_y, &primary.text);

            if screen.show_dividers && i + 1 < active.len() {
                canvas.draw_dotted_h_line(2, top + row_height, w - 4, true);
            }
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
        if !slot.is_active() {
            return;
        }

        let w = canvas.width as i32;
        let h = canvas.height as i32;
        let mut x = 2;
        let header_y = 1;

        if screen.show_icons && slot.show_icon {
            let icon = MetricCatalog::icon(slot.primary_metric);
            if icon != PixelIconType::None {
                PixelIcons::draw(canvas, x, header_y, icon, true);
                x += PixelIcons::ICON_SIZE + 3;
            }
        }

        let (label, first, second) =
            Self::fit_texts(slot, screen.layout, snapshot, config, w - 2 - x, false);
        if !label.is_empty() {
            PixelFont5x7::draw_text(canvas, x, header_y, &label, 1, 1, true);
            x += PixelFont5x7::measure_width(&label, 1, 1) + 4;
        }
        PixelFont5x7::draw_text(canvas, x, header_y, &first, 1, 1, true);
        if let Some(second) = second {
            PixelFont5x7::draw_text_right_aligned(canvas, w - 2, header_y, &second);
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
        if !slot.is_active() {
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
        let secondary = slot.visible_secondary(screen.layout);
        let has_secondary = secondary != MetricType::None;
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
                secondary,
                config,
                slot.custom_sensor_id.as_deref(),
                slot.decimal_places,
                false,
            );
            let room = (w as usize / 6).saturating_sub(sec.text.chars().count() + 2);
            let label: String = label.chars().take(room).collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(layout: LayoutTemplate) -> ScreenConfig {
        let slot = WidgetSlotConfig {
            secondary_metric: MetricType::CpuTemp,
            ..Default::default()
        };
        ScreenConfig {
            id: "s".to_string(),
            name: "s".to_string(),
            name_key: None,
            enabled: true,
            duration_seconds: 5,
            layout,
            show_icons: true,
            show_dividers: true,
            invert_colors: false,
            slots: vec![slot; MetricCatalog::required_slot_count(layout)],
        }
    }

    fn pixels(screen: &ScreenConfig) -> Vec<u8> {
        OledRenderer
            .render_screen(
                screen,
                &HardwareSnapshot::default(),
                &MetricHistoryStore::new(8),
                &AppConfig::default(),
                OledDeviceSpec::from_profile(Default::default()),
                &AlertStatus::default(),
                false,
                0,
                0,
            )
            .to_gamesense_bytes()
    }

    const LAYOUTS: [LayoutTemplate; 6] = [
        LayoutTemplate::TwoLines,
        LayoutTemplate::ThreeLines,
        LayoutTemplate::Grid2x2,
        LayoutTemplate::ProgressBars,
        LayoutTemplate::Sparkline,
        LayoutTemplate::HeroSingle,
    ];

    #[test]
    fn dividers_are_drawn_in_every_layout_that_has_them() {
        for layout in LAYOUTS {
            let with = screen(layout);
            let mut without = with.clone();
            without.show_dividers = false;
            let differ = pixels(&with) != pixels(&without);
            assert_eq!(differ, layout.has_dividers(), "{layout:?}");
        }
    }

    /// The editor offers an option only where it changes the picture, and everywhere it does.
    #[test]
    fn options_are_offered_exactly_where_they_change_something() {
        let snapshot = HardwareSnapshot {
            cpu_load_percent: Some(41.37),
            cpu_temp_c: Some(51.37),
            cpu_clock_mhz: Some(4137.0),
            cpu_power_watts: Some(61.37),
            gpu_load_percent: Some(41.37),
            gpu_temp_c: Some(51.37),
            gpu_hot_spot_temp_c: Some(51.37),
            gpu_vram_used_mb: Some(3371.0),
            gpu_vram_total_mb: Some(12000.0),
            gpu_vram_percent: Some(28.37),
            gpu_power_watts: Some(61.37),
            gpu_fan_rpm: Some(1037.0),
            gpu_fan_percent: Some(41.37),
            ram_percent: Some(41.37),
            ram_used_gb: Some(13.37),
            ram_available_gb: Some(18.0),
            network_download_bytes_per_sec: Some(137_000.0),
            network_upload_bytes_per_sec: Some(137_000.0),
            storage_temp_c: Some(41.37),
            storage_activity_percent: Some(41.37),
            storage_free_percent: Some(41.37),
            motherboard_temp_c: Some(41.37),
            primary_fan_rpm: Some(1037.0),
            battery_percent: Some(41.37),
            ..Default::default()
        };
        let draw = |screen: &ScreenConfig| {
            OledRenderer
                .render_screen(
                    screen,
                    &snapshot,
                    &MetricHistoryStore::new(8),
                    &AppConfig::default(),
                    OledDeviceSpec::from_profile(Default::default()),
                    &AlertStatus::default(),
                    false,
                    0,
                    0,
                )
                .to_gamesense_bytes()
        };
        for layout in LAYOUTS {
            for metric in MetricCatalog::ALL.iter().map(|m| m.metric_type) {
                if metric == MetricType::None || metric.is_peripheral() || metric.needs_source() {
                    continue;
                }
                let mut base = screen(layout);
                base.slots.truncate(1);
                base.slots[0].primary_metric = metric;
                base.slots[0].secondary_metric = MetricType::None;
                let changed = |change: &dyn Fn(&mut ScreenConfig)| {
                    let mut other = base.clone();
                    change(&mut other);
                    draw(&base) != draw(&other)
                };
                let slot = &base.slots[0];
                let name = format!("{layout:?} {metric:?}");
                assert_eq!(
                    changed(&|s| s.slots[0].show_progress_bar = true),
                    slot.can_choose_bar(layout),
                    "{name}: bar"
                );
                assert_eq!(
                    changed(&|s| s.slots[0].secondary_metric = MetricType::CpuTemp),
                    slot.shows_secondary(layout) && metric.goes_with(MetricType::CpuTemp, layout),
                    "{name}: second metric"
                );
                assert_eq!(
                    changed(&|s| s.show_icons = false),
                    layout.has_icons(),
                    "{name}: icons"
                );
                let decimals = metric.decimals();
                assert_eq!(
                    changed(&|s| s.slots[0].decimal_places = 1),
                    decimals.as_ref().is_some_and(|d| *d.start() == 0),
                    "{name}: one decimal"
                );
                assert_eq!(
                    changed(&|s| s.slots[0].decimal_places = 2),
                    decimals.is_some(),
                    "{name}: two decimals"
                );
            }
        }
    }

    /// With the longest values, labels and every pair of metrics.
    #[test]
    fn texts_on_the_keyboard_never_overlap_or_leave_it() {
        let snapshot = HardwareSnapshot {
            cpu_load_percent: Some(100.0),
            cpu_temp_c: Some(100.0),
            cpu_clock_mhz: Some(5999.0),
            cpu_power_watts: Some(253.0),
            gpu_load_percent: Some(100.0),
            gpu_temp_c: Some(100.0),
            gpu_hot_spot_temp_c: Some(100.0),
            gpu_vram_used_mb: Some(24000.0),
            gpu_vram_total_mb: Some(24576.0),
            gpu_vram_percent: Some(100.0),
            gpu_power_watts: Some(450.0),
            gpu_fan_rpm: Some(3000.0),
            gpu_fan_percent: Some(100.0),
            ram_percent: Some(100.0),
            ram_used_gb: Some(120.0),
            ram_available_gb: Some(8.0),
            network_download_bytes_per_sec: Some(125_000_000.0),
            network_upload_bytes_per_sec: Some(125_000_000.0),
            storage_temp_c: Some(100.0),
            storage_activity_percent: Some(100.0),
            storage_free_percent: Some(100.0),
            motherboard_temp_c: Some(100.0),
            primary_fan_rpm: Some(3000.0),
            battery_percent: Some(100.0),
            ..Default::default()
        };
        let config = AppConfig {
            network_speed_unit: crate::models::NetworkSpeedUnit::BitsPerSecond,
            ..Default::default()
        };
        let metrics = || MetricCatalog::ALL.iter().map(|m| m.metric_type);
        let mut problems = Vec::new();
        for layout in LAYOUTS {
            for (first, second) in metrics().flat_map(|a| metrics().map(move |b| (a, b))) {
                for label in [None, Some("WWWWWWWWWWWW".to_string())] {
                    let mut screen = screen(layout);
                    for slot in &mut screen.slots {
                        slot.primary_metric = first;
                        slot.secondary_metric = second;
                        slot.custom_label = label.clone();
                        slot.decimal_places = 2;
                    }
                    let canvas = OledRenderer.render_screen(
                        &screen,
                        &snapshot,
                        &MetricHistoryStore::new(8),
                        &config,
                        OledDeviceSpec::from_profile(Default::default()),
                        &AlertStatus::default(),
                        false,
                        0,
                        0,
                    );
                    for (i, (text, [left, top, right, bottom])) in canvas.texts.iter().enumerate() {
                        let name = format!("{layout:?} {first:?} {second:?}: '{text}'");
                        if *left < 0 || *right > canvas.width as i32 {
                            problems.push(format!("{name} leaves the screen"));
                        }
                        for (other, [l, t, r, b]) in &canvas.texts[i + 1..] {
                            if left < r && l < right && top < b && t < bottom {
                                problems.push(format!("{name} covers '{other}'"));
                            }
                        }
                    }
                }
            }
        }
        let shown = problems.iter().take(20).cloned().collect::<Vec<_>>();
        assert!(problems.is_empty(), "{}: {shown:#?}", problems.len());
    }

    #[test]
    fn a_date_goes_only_with_the_time() {
        use MetricType::{ClockDate, ClockTime, ClockTimeShort, CpuTemp, GpuTemp, None};
        let row = LayoutTemplate::TwoLines;
        assert!(ClockDate.goes_with(ClockTime, row) && ClockTimeShort.goes_with(ClockDate, row));
        assert!(ClockDate.goes_with(None, row) && CpuTemp.goes_with(GpuTemp, row));
        for (a, b) in [
            (ClockDate, ClockDate),
            (ClockDate, CpuTemp),
            (CpuTemp, ClockDate),
            (ClockTime, ClockTimeShort),
            (CpuTemp, CpuTemp),
        ] {
            assert!(!a.goes_with(b, row), "{a:?} {b:?}");
        }
        assert!(ClockTime.goes_with(CpuTemp, LayoutTemplate::HeroSingle));
    }

    #[test]
    fn a_new_metric_drops_the_standard_label_of_the_old_one() {
        let mut slot = WidgetSlotConfig {
            custom_label: Some("DL".to_string()),
            ..Default::default()
        };
        slot.set_primary_metric(MetricType::ClockTime);
        assert_eq!(slot.effective_label(), "CLK");
        slot.custom_label = Some("Kyiv".to_string());
        slot.set_primary_metric(MetricType::CpuLoad);
        assert_eq!(slot.effective_label(), "Kyiv");
    }

    #[test]
    fn a_field_that_is_off_gives_its_place_to_the_others() {
        for layout in [
            LayoutTemplate::TwoLines,
            LayoutTemplate::ThreeLines,
            LayoutTemplate::ProgressBars,
        ] {
            let full = screen(layout);
            let mut first = full.clone();
            first.slots[0].enabled = false;
            let mut last = full.clone();
            last.slots.last_mut().unwrap().enabled = false;
            assert_eq!(pixels(&first), pixels(&last), "{layout:?}");
            assert_ne!(pixels(&first), pixels(&full), "{layout:?}");

            let mut none = full.clone();
            none.slots.iter_mut().for_each(|s| s.enabled = false);
            assert!(pixels(&none).iter().all(|b| *b == 0), "{layout:?}");
        }
    }

    #[test]
    fn font_covers_all_interface_languages() {
        let unknown = PixelFont5x7::glyph('\u{2603}');
        let letters = "ÄÖÜäöüßẞĄĆĘŁŃÓŚŹŻąćęłńóśźż\
                       ČÁĎÉĚÍŇŘŠŤÚŮÝŽčáďéěíňřšťúůýž\
                       АБВГҐДЕЄЖЗИІЇЙКЛМНОПРСТУФХЦЧШЩЬЮЯ\
                       абвгґдеєжзиіїйклмнопрстуфхцчшщьюя’–—";
        for c in letters.chars() {
            assert_ne!(PixelFont5x7::glyph(c), unknown, "no glyph for {c}");
        }
    }

    #[test]
    fn alert_titles_fit_between_the_icons_in_every_language() {
        let kinds = [
            AlertKind::Cpu,
            AlertKind::Gpu,
            AlertKind::CpuAndGpu,
            AlertKind::LowBattery,
            AlertKind::Test,
        ];
        for lang in AppLanguage::ALL {
            for kind in kinds {
                let title = kind.title_in(lang);
                assert!(!title.starts_with("Oled_"), "{title}");
                let width = PixelFont5x7::measure_width(&title, 1, 1);
                assert!(width <= 128 - 2 * 14, "{title} is {width} px wide");
            }
        }
    }
}
