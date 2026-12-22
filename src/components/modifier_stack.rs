//! The modifier stack panel: one card per modifier, reorderable by drag.
//!
//! Each card's panel resolves its numbers against the size that modifier
//! actually receives -- plan::stage_inputs at its position -- not the source.
//! The two differ as soon as anything upstream resizes or crops, and resolving
//! against the wrong one shows a value the render will not honor.

use iced::alignment::Vertical;
use iced::widget::rule;
use iced::widget::scrollable::{Direction, Scrollbar};
use iced::widget::svg::Handle;
use iced::widget::{Space, button, column, container, mouse_area, row, scrollable, svg, text};
use iced::{Element, Length, Padding, mouse};

use crate::app::{EditMsg, Message};
use crate::modifiers::plan::{ImageSpec, stage_inputs};
use crate::modifiers::{Modifier, ViewCtx, kinds::CropRatio};
use crate::styles::{
    PAD, modifier_active_card_style, modifier_card_style, modifier_disabled_card_style,
    modifier_drop_indicator_style, plain_icon_button_style, svg_style,
};
use crate::widgets::modifier_picker::ModifierPicker;

pub fn view<'a>(
    modifiers: &'a [Modifier],
    active: Option<usize>,
    dragging: Option<usize>,
    drag_target: Option<usize>,
    ctx: ViewCtx,
    timed: bool,
) -> Element<'a, Message> {
    let n = modifiers.len();
    let stage_sizes = ctx.image_size.map(|(w, h)| {
        stage_inputs(ImageSpec::new(w, h), modifiers)
            .into_iter()
            .map(|s| (s.w, s.h))
            .collect::<Vec<_>>()
    });
    let mut stack_col = column![];
    for (i, modifier) in modifiers.iter().enumerate() {
        let show_indicator = matches!((dragging, drag_target),
            (Some(src), Some(tgt)) if tgt == i && src != i);
        stack_col = stack_col.push(gap(show_indicator));
        let ctx = ViewCtx {
            image_size: stage_sizes
                .as_ref()
                .and_then(|s| s.get(i).copied())
                .or(ctx.image_size),
            ..ctx
        };
        stack_col = stack_col.push(card(
            i,
            modifier,
            active == Some(i),
            dragging.is_some(),
            ctx,
        ));
    }
    let show_trailing = matches!((dragging, drag_target),
        (Some(_), Some(tgt)) if tgt == n);
    stack_col = stack_col.push(gap(show_trailing));
    stack_col = stack_col.push(
        mouse_area(Space::new().height(20).width(Length::Fill))
            .on_enter(EditMsg::DragHover(n).into()),
    );

    mouse_area(
        column![
            scrollable(stack_col.padding(PAD))
                .height(Length::Fill)
                .direction(Direction::Vertical(
                    Scrollbar::new().width(4).scroller_width(4),
                )),
            container(add_row(timed)).padding(PAD).width(Length::Fill),
        ]
        .height(Length::Fill),
    )
    .on_press(EditMsg::ClearActive.into())
    .into()
}

fn gap<'a>(show_indicator: bool) -> Element<'a, Message> {
    if show_indicator {
        column![
            Space::new().height(1),
            container(Space::new().height(2))
                .width(Length::Fill)
                .style(modifier_drop_indicator_style),
            Space::new().height(1),
        ]
        .into()
    } else {
        Space::new().height(4).into()
    }
}

fn icon_btn<'a>(icon: &'static [u8], msg: Message) -> Element<'a, Message> {
    button(
        svg(Handle::from_memory(icon))
            .style(svg_style)
            .width(Length::Fixed(18.0))
            .height(Length::Fixed(18.0)),
    )
    .padding(Padding::from([1, 1]))
    .style(plain_icon_button_style)
    .on_press(msg)
    .into()
}

fn reset_msg(index: usize, modifier: &Modifier, ctx: ViewCtx) -> Option<EditMsg> {
    match modifier.kind.as_crop() {
        Some(c) => {
            let full = ctx.image_size.is_some_and(|(w, h)| {
                (c.x, c.y, c.width, c.height) == (0.0, 0.0, w as f32, h as f32)
            });
            (!full || ctx.crop_ratio != CropRatio::Free).then_some(EditMsg::ResetCrop(index))
        }
        None => modifier
            .kind
            .can_reset()
            .then_some(EditMsg::ResetModifier(index)),
    }
}

fn reset_btn<'a>(index: usize, modifier: &Modifier, ctx: ViewCtx) -> Element<'a, Message> {
    if let Some(msg) = reset_msg(index, modifier, ctx) {
        icon_btn(include_bytes!("../../assets/icons/reset.svg"), msg.into())
    } else {
        iced::widget::Space::new().width(Length::Fixed(20.0)).into()
    }
}

fn disabled_name_style(theme: &iced::Theme) -> text::Style {
    text::Style {
        color: Some(
            theme
                .extended_palette()
                .background
                .base
                .text
                .scale_alpha(0.45),
        ),
    }
}

fn card<'a>(
    index: usize,
    modifier: &'a Modifier,
    is_active: bool,
    dragging: bool,
    ctx: ViewCtx,
) -> Element<'a, Message> {
    let arrow_icon: &'static [u8] = if modifier.expanded {
        include_bytes!("../../assets/icons/down.svg")
    } else {
        include_bytes!("../../assets/icons/right.svg")
    };
    let circle_icon: &'static [u8] = if modifier.enabled {
        include_bytes!("../../assets/icons/circle-filled.svg")
    } else {
        include_bytes!("../../assets/icons/circle.svg")
    };

    let grip = mouse_area(
        svg(Handle::from_memory(include_bytes!(
            "../../assets/icons/grip.svg"
        )))
        .style(svg_style)
        .width(Length::Fixed(18.0))
        .height(Length::Fixed(18.0)),
    )
    .on_press(EditMsg::DragStart(index).into())
    .interaction(if dragging {
        mouse::Interaction::Grabbing
    } else {
        mouse::Interaction::Grab
    });

    let header = row![
        grip,
        icon_btn(arrow_icon, EditMsg::ToggleExpanded(index).into()),
        container(
            text(modifier.kind.name())
                .size(10)
                .wrapping(text::Wrapping::None)
                .style(if modifier.enabled {
                    text::default
                } else {
                    disabled_name_style
                }),
        )
        .width(Length::Fill)
        .clip(true),
        reset_btn(index, modifier, ctx),
        icon_btn(circle_icon, EditMsg::ToggleEnabled(index).into()),
        icon_btn(
            include_bytes!("../../assets/icons/close.svg"),
            EditMsg::Remove(index).into(),
        ),
    ]
    .align_y(Vertical::Center)
    .spacing(2);

    let mut card_col = column![header].spacing(5);

    if modifier.expanded {
        card_col = card_col.push(rule::horizontal(1));
        card_col = card_col.push(modifier.kind.view(index, ctx));
    }

    let card_area = mouse_area(
        container(card_col)
            .style(match (is_active, modifier.enabled) {
                (_, false) => modifier_disabled_card_style,
                (true, true) => modifier_active_card_style,
                (false, true) => modifier_card_style,
            })
            .padding([6.0, PAD])
            .width(Length::Fill),
    )
    .on_release(EditMsg::SetActive(index).into())
    .on_enter(EditMsg::DragHover(index).into());

    if dragging {
        card_area.interaction(mouse::Interaction::Grabbing).into()
    } else {
        card_area.into()
    }
}

fn add_row<'a>(timed: bool) -> Element<'a, Message> {
    ModifierPicker::new(|t| EditMsg::Add(t).into())
        .width(Length::Fill)
        .timed(timed)
        .into()
}

#[cfg(test)]
mod reset_tests {
    use super::*;
    use crate::modifiers::{ModifierKind, kinds::Crop};

    #[test]
    fn a_crop_card_resets_to_the_whole_frame_once_it_crops() {
        let ctx = ViewCtx {
            image_size: Some((40, 30)),
            ..ViewCtx::default()
        };
        let crop = |w| {
            Modifier::new(ModifierKind::Crop(Crop {
                x: 0.0,
                y: 0.0,
                width: w,
                height: 30.0,
            }))
        };
        assert!(reset_msg(0, &crop(40.0), ctx).is_none());
        assert!(matches!(
            reset_msg(3, &crop(20.0), ctx),
            Some(EditMsg::ResetCrop(3))
        ));
        let square = ViewCtx {
            crop_ratio: CropRatio::Square,
            ..ctx
        };
        assert!(matches!(
            reset_msg(0, &crop(40.0), square),
            Some(EditMsg::ResetCrop(0))
        ));
    }
}
