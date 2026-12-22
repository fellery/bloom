//! Drives a real widget through iced's Widget trait without a window.
//!
//! The software renderer stands in for the GPU one: update and layout need a
//! renderer to exist, and only text measurement ever touches it. Messages the
//! widget publishes are collected per event, so a test can assert on what one
//! click or key press would have sent to the app.

use iced::advanced::layout::{self, Layout};
use iced::advanced::overlay::Nested;
use iced::advanced::widget::Tree;
use iced::advanced::{Shell, clipboard};
use iced::keyboard::{self, Key};
use iced::{Element, Event, Font, Pixels, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

pub struct Harness<'a, Message> {
    element: Element<'a, Message, Theme, Renderer>,
    tree: Tree,
    renderer: Renderer,
    node: layout::Node,
}

impl<'a, Message> Harness<'a, Message> {
    pub fn new(element: impl Into<Element<'a, Message, Theme, Renderer>>, size: Size) -> Self {
        let mut element = element.into();
        let renderer =
            Renderer::Secondary(iced_tiny_skia::Renderer::new(Font::DEFAULT, Pixels(16.0)));
        let mut tree = Tree::new(&element);
        let node = element.as_widget_mut().layout(
            &mut tree,
            &renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
        Self {
            element,
            tree,
            renderer,
            node,
        }
    }

    pub fn rebuild(&mut self, element: impl Into<Element<'a, Message, Theme, Renderer>>) {
        self.element = element.into();
        self.tree.diff(&self.element);
        let size = self.node.size();
        self.node = self.element.as_widget_mut().layout(
            &mut self.tree,
            &self.renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
    }

    pub fn center(&self) -> Point {
        let s = self.node.size();
        Point::new(s.width / 2.0, s.height / 2.0)
    }

    pub fn send(&mut self, event: Event, cursor: Point) -> (bool, Vec<Message>) {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let viewport = Rectangle::new(Point::ORIGIN, self.node.size());
        self.element.as_widget_mut().update(
            &mut self.tree,
            &event,
            Layout::new(&self.node),
            mouse::Cursor::Available(cursor),
            &self.renderer,
            &mut clipboard::Null,
            &mut shell,
            &viewport,
        );
        let captured = shell.is_event_captured();
        drop(shell);
        self.relayout_if_needed();
        (captured, messages)
    }

    pub fn send_to_overlays(&mut self, event: Event, at: Point) -> Vec<Message> {
        let mut messages = Vec::new();
        let size = self.node.size();
        if let Some(overlay) = self.element.as_widget_mut().overlay(
            &mut self.tree,
            Layout::new(&self.node),
            &self.renderer,
            &Rectangle::new(Point::ORIGIN, size),
            Vector::ZERO,
        ) {
            let mut nested = Nested::new(overlay);
            let node = nested.layout(&self.renderer, size);
            let mut shell = Shell::new(&mut messages);
            nested.update(
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(at),
                &self.renderer,
                &mut clipboard::Null,
                &mut shell,
            );
        }
        messages
    }

    fn relayout_if_needed(&mut self) {
        let size = self.node.size();
        self.node = self.element.as_widget_mut().layout(
            &mut self.tree,
            &self.renderer,
            &layout::Limits::new(Size::ZERO, size),
        );
    }

    pub fn click(&mut self, at: Point) -> Vec<Message> {
        let mut out = self
            .send(
                Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                at,
            )
            .1;
        out.extend(
            self.send(
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                at,
            )
            .1,
        );
        out
    }

    pub fn wheel(&mut self, lines: f32, at: Point) -> (bool, Vec<Message>) {
        self.send(
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { x: 0.0, y: lines },
            }),
            at,
        )
    }

    pub fn hover(&mut self, at: Point) -> bool {
        let mut messages = Vec::new();
        let mut shell = Shell::new(&mut messages);
        let viewport = Rectangle::new(Point::ORIGIN, self.node.size());
        self.element.as_widget_mut().update(
            &mut self.tree,
            &Event::Mouse(mouse::Event::CursorMoved { position: at }),
            Layout::new(&self.node),
            mouse::Cursor::Available(at),
            &self.renderer,
            &mut clipboard::Null,
            &mut shell,
            &viewport,
        );
        !matches!(shell.redraw_request(), iced::window::RedrawRequest::Wait)
    }

    pub fn interaction(&self, at: Point) -> mouse::Interaction {
        let viewport = Rectangle::new(Point::ORIGIN, self.node.size());
        self.element.as_widget().mouse_interaction(
            &self.tree,
            Layout::new(&self.node),
            mouse::Cursor::Available(at),
            &viewport,
            &self.renderer,
        )
    }

    pub fn modifiers(&mut self, modifiers: keyboard::Modifiers) {
        self.send(
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)),
            Point::ORIGIN,
        );
    }

    pub fn key(&mut self, key: Key) -> (bool, Vec<Message>) {
        let text = match &key {
            Key::Character(c) => Some(c.clone()),
            _ => None,
        };
        self.send(
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Unidentified(
                    keyboard::key::NativeCode::Unidentified,
                ),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::default(),
                text,
                repeat: false,
            }),
            Point::ORIGIN,
        )
    }
}
