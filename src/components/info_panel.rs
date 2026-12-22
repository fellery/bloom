//! The side panel: file metadata, image properties, EXIF, and the eyedropper
//! readout.
//!
//! The pixel preview magnifies a small neighborhood of the cursor with nearest
//! sampling, so individual pixels stay square. The crosshair over it is four
//! arms with a gap in the middle rather than two full lines, which leaves the
//! sampled pixel uncovered. Each arm is stroked twice, black under white, so it
//! stays visible over any image.
//!
//! Long filenames are truncated in the middle of the stem rather than at the
//! end, since the extension is usually the part worth keeping.
//!
//! Clicking a value copies it. The filename copies in full however it is
//! shortened, and the cursor rows copy the last pixel hovered, which is still
//! on show once the cursor has left the image for the panel.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use iced::alignment::{Horizontal, Vertical};
use iced::widget::canvas::{self, Canvas, Frame, Stroke};
use iced::widget::image::{self, FilterMethod};
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::svg::Handle;
use iced::widget::tooltip::Position;
use iced::widget::{Space, button, column, container, row, scrollable, stack, svg, text};
use iced::{Color, Element, Length, Padding, Point, Rectangle, Renderer, Theme, mouse};

use crate::app::Message;
use crate::gallery::Gallery;
use crate::styles::{
    INFO_CHANNEL_COL_WIDTH, INFO_HEADER_LABEL_SIZE, INFO_HISTOGRAM_HEIGHT, INFO_PANEL_WIDTH,
    INFO_ROW_FONT_SIZE, INFO_SECTION_GAP, INFO_SECTION_SPACING, MONO, MONO_MEDIUM, PAD,
    RULE_HEIGHT, bar_style, color_swatch_style, info_section_header_style, muted_text,
    panel_divider_style, svg_color_style,
};
use crate::ui::{format_duration, with_tooltip_delay};
use crate::wgpu::view_program::{Histogram as HistogramData, ViewProgram};
use crate::widgets::histogram::Histogram;

const FILENAME_MAX_CHARS: usize = 18;

#[cfg(feature = "av")]
pub struct VideoPanel<'a> {
    pub meta: &'a crate::wgpu::media::video::VideoMeta,
    pub fps: f64,
    pub rotation: u8,
    pub position: Duration,
    pub duration: Duration,
    pub frame: u64,
    pub frame_count: u64,
}

struct Crosshair {
    pixel_size: f32,
}

impl canvas::Program<Message> for Crosshair {
    type State = ();

    fn draw(
        &self,
        _state: &(),
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<canvas::Geometry<Renderer>> {
        let mut frame = Frame::new(renderer, bounds.size());
        let cx = bounds.width / 2.0;
        let cy = bounds.height / 2.0;
        let gap = self.pixel_size / 2.0;

        let arms = [
            (Point::new(0.0, cy), Point::new(cx - gap, cy)),
            (Point::new(cx + gap, cy), Point::new(bounds.width, cy)),
            (Point::new(cx, 0.0), Point::new(cx, cy - gap)),
            (Point::new(cx, cy + gap), Point::new(cx, bounds.height)),
        ];

        for (color, width) in [(Color::BLACK, 4.0_f32), (Color::WHITE, 2.0_f32)] {
            let stroke = Stroke {
                style: canvas::stroke::Style::Solid(color),
                width,
                line_cap: canvas::LineCap::Square,
                ..Stroke::default()
            };
            for (from, to) in arms {
                frame.stroke(&canvas::Path::line(from, to), stroke);
            }
        }

        vec![frame.into_geometry()]
    }
}

fn section_header(
    label: &'static str,
    header_color: Color,
    collapsed: bool,
) -> Element<'static, Message> {
    let arrow_bytes: &'static [u8] = if collapsed {
        include_bytes!("../../assets/icons/right.svg")
    } else {
        include_bytes!("../../assets/icons/down.svg")
    };
    let rule = container(Space::new())
        .width(Length::Fill)
        .height(Length::Fixed(RULE_HEIGHT))
        .style(panel_divider_style);

    let content = row![
        svg(Handle::from_memory(arrow_bytes))
            .style(svg_color_style(header_color))
            .width(Length::Fixed(20.0))
            .height(Length::Fixed(20.0)),
        Space::new().width(PAD - 1.0),
        text(label)
            .size(INFO_HEADER_LABEL_SIZE)
            .color(header_color)
            .font(MONO_MEDIUM),
        Space::new().width(PAD + 1.0),
        rule,
    ]
    .align_y(Vertical::Center)
    .padding([2, 0]);

    button(content)
        .on_press(Message::ToggleInfoSection(label))
        .padding(0)
        .style(info_section_header_style)
        .width(Length::Fill)
        .into()
}

fn row_item<'a>(lbl: &'a str, val: impl ToString, muted: Color) -> Element<'a, Message> {
    let val = val.to_string();
    copy_row(lbl, val.clone(), val, muted)
}

fn copy_row<'a>(lbl: &'a str, shown: String, copied: String, muted: Color) -> Element<'a, Message> {
    row![
        text(lbl)
            .size(INFO_ROW_FONT_SIZE)
            .color(muted)
            .font(MONO)
            .width(Length::Fill),
        button(
            text(shown)
                .size(INFO_ROW_FONT_SIZE)
                .font(MONO)
                .align_x(Horizontal::Right),
        )
        .padding(0)
        .style(crate::styles::info_value_style)
        .on_press(Message::CopyValue {
            label: lbl.to_lowercase(),
            value: copied,
        }),
    ]
    .into()
}

#[cfg(feature = "av")]
fn push_opt<'a>(
    rows: &mut Vec<Element<'a, Message>>,
    label: &'a str,
    value: &'a Option<String>,
    muted: Color,
) {
    if let Some(v) = value {
        rows.push(row_item(label, v, muted));
    }
}

fn color_row<'a>(rgba: [u8; 4], muted: Color) -> Element<'a, Message> {
    let [r, g, b, a] = rgba;
    let color = Color {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: a as f32 / 255.0,
    };
    let swatch = container(Space::new())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(color_swatch_style(color));
    let ch = |v: u8| {
        container(text(format!("{v}")).size(INFO_ROW_FONT_SIZE).font(MONO))
            .width(Length::Fixed(INFO_CHANNEL_COL_WIDTH))
            .align_x(Horizontal::Right)
    };
    row![
        text("RGBA")
            .size(INFO_ROW_FONT_SIZE)
            .color(muted)
            .font(MONO),
        Space::new().width(PAD * 2.0),
        swatch,
        ch(r),
        ch(g),
        ch(b),
        ch(a),
    ]
    .align_y(Vertical::Center)
    .into()
}

fn truncate_filename(name: &str, max_chars: usize) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, ""),
    };

    if name.chars().count() <= max_chars {
        return name.to_string();
    }

    let ext_chars = ext.chars().count();
    let reserved = 1 + ext_chars;
    if max_chars <= reserved {
        return name.chars().take(max_chars).collect();
    }

    let stem_budget = max_chars - reserved;
    let truncated_stem: String = stem.chars().take(stem_budget).collect();
    format!("{}~{}", truncated_stem, ext)
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{} B", bytes)
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

fn aspect_ratio_str(w: u32, h: u32) -> String {
    let d = gcd(w, h);
    format!("{}:{}", w / d, h / d)
}

#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    path: Option<&'a Path>,
    gallery: &Gallery,
    program: &ViewProgram,
    theme: &Theme,
    info_collapsed: &HashSet<String>,
    pixel_preview_size: u32,
    histogram: Option<&'a HistogramData>,
    #[cfg(feature = "av")] video: Option<VideoPanel<'a>>,
) -> Element<'a, Message> {
    let muted = muted_text(theme);

    let header_color = muted;

    let mut first_section = true;
    let mut push_section = |rows: &mut Vec<Element<'a, Message>>,
                            label: &'static str,
                            has_content: bool,
                            section: Vec<Element<'a, Message>>| {
        if has_content || !section.is_empty() {
            if !first_section {
                rows.push(Space::new().height(INFO_SECTION_GAP).into());
            }
            first_section = false;
            let collapsed = info_collapsed.contains(label);
            let mut block = vec![section_header(label, header_color, collapsed)];
            if !collapsed {
                block.extend(section);
            }
            rows.push(
                column(block)
                    .spacing(INFO_SECTION_SPACING)
                    .width(Length::Fill)
                    .into(),
            );
        }
    };

    let mut rows: Vec<Element<'a, Message>> = Vec::new();

    let mut file_rows: Vec<Element<'a, Message>> = Vec::new();
    if let Some(p) = path {
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            let filename_row = copy_row(
                "Filename",
                truncate_filename(name, FILENAME_MAX_CHARS),
                name.to_string(),
                muted,
            );
            file_rows.push(if let Some(path_str) = p.to_str() {
                with_tooltip_delay(filename_row, path_str, Position::Right, Duration::ZERO)
            } else {
                filename_row
            });
        }
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            file_rows.push(row_item("Format", ext.to_ascii_uppercase(), muted));
        }
    }
    let count = gallery.len();
    if count > 0 && gallery.current().is_some() {
        file_rows.push(row_item(
            "In folder",
            format!("{} / {}", gallery.position() + 1, count),
            muted,
        ));
    }
    push_section(&mut rows, "FILE", false, file_rows);

    let mut image_rows: Vec<Element<'a, Message>> = Vec::new();
    if let Some((w, h)) = program.image_size() {
        image_rows.push(row_item("Dimensions", format!("{} x {}", w, h), muted));
        image_rows.push(row_item("Aspect ratio", aspect_ratio_str(w, h), muted));
    }
    image_rows.push(row_item(
        "Scale",
        format!("{:.0}%", program.zoom() * 100.0),
        muted,
    ));
    #[cfg(feature = "av")]
    let is_video = video.is_some();
    #[cfg(not(feature = "av"))]
    let is_video = false;
    if let Some(bd) = program.bit_depth().filter(|_| !is_video) {
        image_rows.push(row_item(
            "Bit depth",
            match bd {
                32 => "32-bit float",
                16 => "16-bit",
                _ => "8-bit",
            },
            muted,
        ));
    }
    if let Some(cs) = program.color_space() {
        image_rows.push(row_item("Profile", cs, muted));
    }
    if let Some(dpi) = program.exif().and_then(|e| e.dpi.as_deref()) {
        image_rows.push(row_item("DPI", dpi, muted));
    }
    if let Some(size) = gallery.file_size() {
        image_rows.push(row_item("File size", format_size(size), muted));
    }
    if let Some(bytes) = program.decoded_size_bytes() {
        image_rows.push(row_item("RAM", format_size(bytes as u64), muted));
    }
    if let Some(bytes) = program.vram_usage_bytes() {
        image_rows.push(row_item("VRAM", format_size(bytes as u64), muted));
    }
    #[cfg(feature = "av")]
    if let Some(v) = &video {
        image_rows.push(row_item(
            "Position",
            format!(
                "{} / {}",
                format_duration(v.position),
                format_duration(v.duration)
            ),
            muted,
        ));
        if v.frame_count > 0 {
            image_rows.push(row_item(
                "Frame",
                format!("{} / {}", v.frame.min(v.frame_count), v.frame_count),
                muted,
            ));
        }
    }
    push_section(&mut rows, "IMAGE", false, image_rows);

    #[cfg(feature = "av")]
    if let Some(v) = &video {
        let m = v.meta;
        let mut video_rows: Vec<Element<'a, Message>> = Vec::new();
        push_opt(&mut video_rows, "Codec", &m.codec, muted);
        if v.fps > 0.0 {
            video_rows.push(row_item("Frame rate", format!("{:.2} fps", v.fps), muted));
        }
        video_rows.push(row_item("Duration", format_duration(v.duration), muted));
        for (label, value) in [
            ("Bitrate", &m.bitrate),
            ("Pixel fmt", &m.pixel_format),
            ("Bit depth", &m.bit_depth),
            ("Color", &m.color_space),
        ] {
            push_opt(&mut video_rows, label, value, muted);
        }
        if v.rotation != 0 {
            video_rows.push(row_item(
                "Rotation",
                format!("{}°", v.rotation as u32 * 90),
                muted,
            ));
        }
        push_section(&mut rows, "VIDEO", false, video_rows);

        let mut audio_rows: Vec<Element<'a, Message>> = Vec::new();
        for (label, value) in [
            ("Codec", &m.audio_codec),
            ("Sample rate", &m.audio_sample_rate),
            ("Channels", &m.audio_channels),
            ("Bitrate", &m.audio_bitrate),
        ] {
            push_opt(&mut audio_rows, label, value, muted);
        }
        push_section(&mut rows, "AUDIO", false, audio_rows);
    }

    let mut anim_rows: Vec<Element<'a, Message>> = Vec::new();
    if let Some((frame, total)) = program.animation_info() {
        anim_rows.push(row_item(
            "Frame",
            format!("{} / {}", frame + 1, total),
            muted,
        ));
    }
    if let Some((ts, dur)) = program
        .animation_timestamp()
        .zip(program.animation_duration())
    {
        anim_rows.push(row_item(
            "Time",
            format!("{} – {}", format_duration(ts), format_duration(dur)),
            muted,
        ));
    }
    push_section(&mut rows, "ANIMATION", false, anim_rows);

    let mut camera_rows: Vec<Element<'a, Message>> = Vec::new();
    if let Some(exif) = program.exif() {
        for (label, value) in [
            ("Make", &exif.make),
            ("Model", &exif.model),
            ("Date", &exif.datetime),
            ("Exposure", &exif.exposure_time),
            ("Aperture", &exif.f_number),
            ("ISO", &exif.iso),
            ("Focal len", &exif.focal_length),
            ("GPS", &exif.gps),
        ] {
            if let Some(v) = value {
                camera_rows.push(row_item(label, v, muted));
            }
        }
    }
    push_section(&mut rows, "EXIF", false, camera_rows);

    let cursor_collapsed = info_collapsed.contains("CURSOR");
    let mut cursor_rows: Vec<Element<'a, Message>> = Vec::new();
    let mut cursor_has_content = false;
    if let Some((px, py, uv, rgba)) = program.cursor_info() {
        cursor_has_content = true;
        if !cursor_collapsed && let Some(pixels) = program.cursor_pixels(pixel_preview_size) {
            let display_size = INFO_PANEL_WIDTH - PAD * 4.0;
            let pixel_size = display_size / pixel_preview_size as f32;
            let handle = image::Handle::from_rgba(pixel_preview_size, pixel_preview_size, pixels);
            cursor_rows.push(
                stack![
                    image::Image::new(handle)
                        .filter_method(FilterMethod::Nearest)
                        .width(Length::Fill)
                        .height(Length::Fixed(display_size)),
                    Canvas::new(Crosshair { pixel_size })
                        .width(Length::Fixed(display_size))
                        .height(Length::Fixed(display_size)),
                ]
                .into(),
            );
        }
        cursor_rows.push(color_row(rgba, muted));
        cursor_rows.push(row_item("Hex", crate::ui::hex_color(rgba), muted));
        cursor_rows.push(row_item("Pixel", format!("({}, {})", px, py), muted));
        cursor_rows.push(row_item("UV", format!("({:.3}, {:.3})", uv.x, uv.y), muted));
    }
    push_section(&mut rows, "CURSOR", cursor_has_content, cursor_rows);

    let mut histogram_rows: Vec<Element<'a, Message>> = Vec::new();
    if let Some(histogram) = histogram {
        histogram_rows.push(
            Histogram::new(histogram.0, histogram.1, histogram.2)
                .height(INFO_HISTOGRAM_HEIGHT)
                .into(),
        );
    }
    push_section(
        &mut rows,
        "HISTOGRAM",
        program.image_size().is_some(),
        histogram_rows,
    );

    let pad = PAD * 2.0;
    let content = column(rows).padding(Padding {
        top: 0.0,
        right: pad,
        bottom: pad,
        left: pad,
    });

    container(
        scrollable(content)
            .width(Length::Fill)
            .direction(Direction::Vertical(
                Scrollbar::new().width(4).scroller_width(4),
            )),
    )
    .style(bar_style)
    .height(Length::Fill)
    .width(Length::Fixed(INFO_PANEL_WIDTH))
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::test_harness::Harness;
    use iced::Size;

    #[test]
    fn clicking_a_value_copies_it_in_full() {
        let mut h = Harness::new(
            copy_row(
                "Filename",
                "a-very~.png".into(),
                "a-very-long-name.png".into(),
                Color::BLACK,
            ),
            Size::new(240.0, 16.0),
        );
        let sent = h.click(Point::new(236.0, 8.0));
        assert!(
            matches!(sent.as_slice(), [Message::CopyValue { label, value }]
                if label == "filename" && value == "a-very-long-name.png"),
            "{sent:?}"
        );
        assert!(
            h.click(Point::new(10.0, 8.0)).is_empty(),
            "a click on the label copied something"
        );
    }
}
