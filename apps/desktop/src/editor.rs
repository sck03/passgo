//! Field input modes come from the core's profile schema.
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::*;
#[derive(Clone)]
pub enum Editor {
    Line(Entity<InputState>),
    Lines(Entity<TextareaState>),
}
impl Editor {
    pub fn value(&self, cx: &App) -> SharedString {
        match self {
            Self::Line(input) => input.read(cx).value(),
            Self::Lines(input) => input.read(cx).value(),
        }
    }
    pub fn render(&self) -> AnyElement {
        match self {
            Self::Line(input) => Input::new(input).into_any_element(),
            Self::Lines(input) => Textarea::new(input).into_any_element(),
        }
    }
    pub fn set(&self, value: String, window: &mut Window, cx: &mut App) {
        match self {
            Self::Line(input) => input.update(cx, |input, cx| input.set_value(value, window, cx)),
            Self::Lines(input) => input.update(cx, |input, cx| input.set_value(value, window, cx)),
        }
    }
}
