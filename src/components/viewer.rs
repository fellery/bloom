//! Assembles the viewer: the shader canvas plus whichever tool overlay is
//! active.
//!
//! A tool picks its target with modifiers::tool_target, shared with the message
//! handling in app::edit so the overlay and the tool cannot disagree about which
//! modifier is being edited. Taking the first match instead meant that with
//! several crops in the stack the overlay edited one the user had not selected.
//!
//! An overlay measures its geometry against the space the program reports uv in,
//! which for the crop overlay is that crop's own stage input. Bounding it by the
//! source instead scaled every drag by the ratio between the two.

use std::collections::HashSet;
use std::path::Path;

use iced::{
    Center, Element, Length, Point, Theme,
    widget::{Space, column, container, shader, stack, text},
};

use crate::{
    app::{Message, Tool},
    components::notifications::NotificationEntry,
    components::{edit_panel, info_panel, notifications},
    gallery::Gallery,
    keybinds::Keymap,
    modifiers::{MediaTiming, Modifier, ViewCtx, kinds::Text},
    styles::{HAIRLINE, PAD, panel_divider_style, spinner_bg_style},
    wgpu::view_program::{Histogram, ViewProgram},
    widgets::{
        context_menu::ContextMenu,
        crop_overlay::CropOverlay,
        draw_overlay::DrawOverlay,
        loading_spinner::Circular,
        menu::{menu_item, menu_item_enabled, menu_separator, styled_menu, sub_menu},
        text_overlay::TextOverlay,
    },
};

pub struct ViewerCtx<'a> {
    pub program: ViewProgram,
    pub loading: Option<&'a str>,
    pub show_info: bool,
    pub show_edit: bool,
    pub show_bottom_bar: bool,
    pub path: Option<&'a Path>,
    pub gallery: &'a Gallery,
    pub theme: &'a Theme,
    pub info_collapsed: &'a HashSet<String>,
    pub notifs: &'a [NotificationEntry],
    pub pixel_preview_size: u32,
    pub selected_tool: &'a Tool,
    pub pen: crate::modifiers::kinds::Pen,
    pub keymap: &'a Keymap,
    pub modifiers: &'a [Modifier],
    pub active_modifier: Option<usize>,
    pub dragging_modifier: Option<usize>,
    pub drag_hover_target: Option<usize>,
    pub histogram: Option<&'a Histogram>,
    pub context_menu: Option<Point>,
    pub on_image: bool,
    pub timing: Option<MediaTiming>,
    #[cfg(feature = "av")]
    pub video_panel: Option<info_panel::VideoPanel<'a>>,
}

type TextLayers<'a> = (Option<(usize, &'a Text)>, Vec<(usize, Text)>);

fn text_layers(modifiers: &[Modifier], active: Option<usize>) -> TextLayers<'_> {
    use crate::modifiers::ModifierKind;
    fn text(m: &Modifier) -> Option<&Text> {
        match &m.kind {
            ModifierKind::Text(t) if m.enabled => Some(t),
            _ => None,
        }
    }
    let active = active.and_then(|i| Some((i, text(modifiers.get(i)?)?)));
    let others = modifiers
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != active.map(|(a, _)| a))
        .filter_map(|(i, m)| Some((i, text(m)?.clone())))
        .collect();
    (active, others)
}

fn vertical_hairline<'a>() -> Element<'a, Message> {
    container(Space::new())
        .width(Length::Fixed(HAIRLINE))
        .height(Length::Fill)
        .style(panel_divider_style)
        .into()
}

pub fn view(ctx: ViewerCtx<'_>) -> Element<'_, Message> {
    let base: Element<'_, Message> = shader(ctx.program.clone())
        .height(Length::Fill)
        .width(Length::Fill)
        .into();

    let notif_overlay = notifications::view(ctx.notifs);

    let image_size = ctx.program.image_size();
    let (img_w, img_h) = image_size
        .map(|(w, h)| (w as f32, h as f32))
        .unwrap_or((1.0, 1.0));

    let mut layers: Vec<Element<'_, Message>> = vec![base];

    if ctx.selected_tool == &Tool::Crop
        && ctx.loading.is_none()
        && let Some(crop_idx) = ctx.program.crop_edit_target()
        && let Some(crop) = ctx.modifiers[crop_idx].kind.as_crop()
    {
        let (stage_w, stage_h) = ctx
            .program
            .crop_overlay_bounds(crop_idx)
            .unwrap_or((img_w, img_h));
        let (x, y, w, h) = ctx.program.crop_overlay_rect(crop_idx).unwrap_or((
            crop.x,
            crop.y,
            crop.width,
            crop.height,
        ));
        layers.push(
            CropOverlay::new(ctx.program.clone(), crop_idx, x, y, w, h, stage_w, stage_h).into(),
        );
    }

    if matches!(ctx.selected_tool, Tool::Draw | Tool::Erase | Tool::Shape) && ctx.loading.is_none()
    {
        use crate::modifiers::ModifierKind;
        let is_drawing = |i: &usize| {
            ctx.modifiers
                .get(*i)
                .is_some_and(|m| m.enabled && matches!(m.kind, ModifierKind::Drawing(_)))
        };
        let idx = ctx.active_modifier.filter(is_drawing).or_else(|| {
            ctx.modifiers
                .iter()
                .rposition(|m| m.enabled && matches!(m.kind, ModifierKind::Drawing(_)))
        });
        if let Some(i) = idx
            && let ModifierKind::Drawing(d) = &ctx.modifiers[i].kind
        {
            let last = d.strokes.last().and_then(|s| s.points.last().copied());
            layers.push(
                DrawOverlay::new(ctx.program.clone(), i, ctx.pen, last)
                    .erasing(ctx.selected_tool == &Tool::Erase)
                    .shapes(ctx.selected_tool == &Tool::Shape)
                    .into(),
            );
        }
    }

    if ctx.selected_tool == &Tool::Text && ctx.loading.is_none() {
        let (active, others) = text_layers(ctx.modifiers, ctx.active_modifier);
        if active.is_some() || !others.is_empty() {
            layers.push(TextOverlay::new(ctx.program.clone(), active, others).into());
        }
    }

    if let Some(filename) = ctx.loading {
        let spinner_overlay = container(
            container(
                column![
                    Circular::new().size(36.0).bar_height(4.0),
                    text(filename).size(12),
                ]
                .spacing(PAD * 2.0)
                .align_x(Center),
            )
            .padding(PAD * 3.0)
            .style(spinner_bg_style),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Center)
        .align_y(Center);
        layers.push(spinner_overlay.into());
    }

    layers.push(notif_overlay);

    let viewer: Element<'_, Message> = stack(layers)
        .height(Length::Fill)
        .width(Length::Fill)
        .into();

    let bottom_bar_label = if ctx.show_bottom_bar {
        "Hide Bottom Bar"
    } else {
        "Show Bottom Bar"
    };
    let has_media = image_size.is_some();
    let has_file = has_media && ctx.path.is_some();
    let menu = styled_menu(
        column![
            menu_item_enabled("Open File Location", Message::OpenFileLocation, has_file),
            menu_separator(),
            sub_menu(
                "Copy",
                styled_menu(
                    column![
                        menu_item_enabled("Image", Message::CopyImage, has_media),
                        menu_item_enabled("Color", Message::CopyColor, ctx.on_image),
                        menu_item_enabled(
                            "Pixel Position",
                            Message::CopyPixelPosition,
                            ctx.on_image
                        ),
                        menu_item_enabled("File Path", Message::CopyPath, has_file),
                        menu_item_enabled(
                            "Edits",
                            Message::CopyEdits,
                            has_media && !ctx.modifiers.is_empty()
                        ),
                    ],
                    150,
                ),
            ),
            menu_separator(),
            menu_item_enabled("Export", Message::ExportImage, has_media),
            menu_item_enabled(crate::app::MOVE_TO_TRASH, Message::MoveToTrash, has_file),
            menu_separator(),
            menu_item(bottom_bar_label, Message::ToggleBottomBar),
        ],
        180,
    );
    let viewer_with_menu: Element<'_, Message> = ContextMenu::new(
        viewer,
        menu,
        ctx.context_menu,
        |p| Message::OpenContextMenu(glam::Vec2::new(p.x, p.y)),
        Message::CloseContextMenu,
    )
    .into();

    if !ctx.show_info && !ctx.show_edit {
        return viewer_with_menu;
    }

    let mut content = iced::widget::Row::new().height(Length::Fill);
    if ctx.show_info && image_size.is_some() {
        content = content.push(info_panel::view(
            ctx.path,
            ctx.gallery,
            &ctx.program,
            ctx.theme,
            ctx.info_collapsed,
            ctx.pixel_preview_size,
            ctx.histogram,
            #[cfg(feature = "av")]
            ctx.video_panel,
        ));
        content = content.push(vertical_hairline());
    }
    content = content.push(viewer_with_menu);
    if ctx.show_edit {
        content = content.push(vertical_hairline());
        content = content.push(edit_panel::view(
            ctx.selected_tool,
            ctx.pen,
            ctx.keymap,
            ctx.modifiers,
            ctx.active_modifier,
            ctx.dragging_modifier,
            ctx.drag_hover_target,
            ViewCtx {
                image_size,
                rotation: ctx.program.rotation(),
                timing: ctx.timing,
                crop_ratio: ctx.program.crop_ratio,
            },
            ctx.timing.is_some(),
        ));
    }
    content.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modifiers::ModifierKind;

    #[test]
    fn the_text_tool_offers_only_enabled_text_layers() {
        let layer = |enabled: bool| {
            let mut m = Modifier::new(ModifierKind::Text(Text::default()));
            m.enabled = enabled;
            m
        };
        let stack = [layer(true), layer(false), layer(true)];

        let (active, others) = text_layers(&stack, Some(1));
        assert!(
            active.is_none(),
            "a disabled layer was made the active box, so typing edits text \
             the user cannot see"
        );
        let offered: Vec<usize> = others.iter().map(|(i, _)| *i).collect();
        assert_eq!(offered, [0, 2], "a disabled layer is still clickable");
    }
}
