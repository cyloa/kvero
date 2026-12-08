//! What the panels over the window share: what an input to one comes to ([`ModalReply`]), and
//! how a form shown in a [`FormDialog`](kvero_ui::widgets::form_dialog::FormDialog) is focused
//! and drawn as one ([`form_overlay!`]). The stack of panels and what their answers do are
//! `state::modal`'s.

use kvero_ui::widgets::Reply;
use kvero_ui::widgets::form::FormAction;

/// What came of an input to a modal panel, for the window to act on. A form reacts to its own
/// fields itself (a field that fills in another, a note that follows a choice); what it hands
/// on is what needs the window: its answer.
#[derive(Debug)]
pub enum ModalReply<A> {
    /// Taken; whether to draw again.
    Redraw(bool),
    /// Done without an answer (Esc, Cancel): the panel goes.
    Close,
    /// The panel's answer.
    Act(A),
}

impl<A> ModalReply<A> {
    /// The same reply with the answer made into another.
    pub fn map<B>(self, f: impl FnOnce(A) -> B) -> ModalReply<B> {
        match self {
            ModalReply::Redraw(r) => ModalReply::Redraw(r),
            ModalReply::Close => ModalReply::Close,
            ModalReply::Act(a) => ModalReply::Act(f(a)),
        }
    }

    /// A widget's reply that was not an answer.
    pub fn shown<X>(r: &Reply<X>) -> ModalReply<A> {
        ModalReply::Redraw(r.redraw())
    }
}

impl<A: PartialEq> ModalReply<A> {
    /// A form's reply as its panel's, for a form whose buttons are its answers: Esc and the
    /// `cancel` button close the panel, another button is the answer, and the rest (a field
    /// that changed, which the form took care of) only wants drawing.
    pub fn of_form(r: Reply<FormAction<A>>, cancel: A) -> ModalReply<A> {
        match r {
            Reply::Action(FormAction::Pressed(b)) if b != cancel => ModalReply::Act(b),
            Reply::Action(FormAction::Pressed(_) | FormAction::Cancel) => ModalReply::Close,
            r => ModalReply::shown(&r),
        }
    }
}

/// Makes a form that shows itself in its `dialog` field, a [`FormDialog`], an
/// [`Overlay`](kvero_ui::widgets::Overlay): the window focuses and draws it as it does the dialog.
///
/// [`FormDialog`]: kvero_ui::widgets::form_dialog::FormDialog
macro_rules! form_overlay {
    ($form:ty) => {
        impl kvero_ui::widgets::Overlay for $form {
            fn set_focused(&mut self, host: &mut dyn kvero_ui::widgets::Host, focused: bool) {
                self.dialog.set_focused(host, focused);
            }

            fn draw(&mut self, c: &mut kvero_ui::canvas::Canvas, ui: &mut kvero_ui::widgets::Ui, window: kvero_ui::canvas::Rect) {
                self.dialog.draw(c, ui, window);
            }
        }
    };
}
pub(crate) use form_overlay;
