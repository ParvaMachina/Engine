//! The event loop: creates the window, translates events and calls the application's
//! [`Handler`].

use std::time::Instant;

use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::WindowId;

use crate::ime::{ImeArea, ImeState};
use crate::input::{InputEvent, InputTranslator};
use crate::window::{Window, WindowConfig};

/// What can go wrong outside the application's own code.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    /// The event loop could not be created or failed while running.
    #[error("event loop error: {0}")]
    EventLoop(String),
    /// The window could not be created.
    #[error("cannot create the window: {0}")]
    Window(String),
}

/// What a [`Handler`] callback can do to the window and the loop.
pub struct Context<'a> {
    window: &'a Window,
    event_loop: &'a ActiveEventLoop,
    ime: &'a mut ImeState,
}

impl Context<'_> {
    /// The window.
    pub fn window(&self) -> &Window {
        self.window
    }

    /// Ends the loop after the current callback.
    pub fn exit(&self) {
        self.event_loop.exit();
    }

    /// `true`: run the loop continuously (a game frame loop); `false`: sleep until an event
    /// arrives or a redraw is requested.
    pub fn set_continuous(&self, continuous: bool) {
        self.event_loop.set_control_flow(if continuous {
            ControlFlow::Poll
        } else {
            ControlFlow::Wait
        });
    }

    /// Sleeps until `deadline` unless an event arrives first (caret blink, animation timers).
    pub fn wait_until(&self, deadline: Instant) {
        self.event_loop
            .set_control_flow(ControlFlow::WaitUntil(deadline));
    }

    /// Asks for a `redraw` callback.
    pub fn request_redraw(&self) {
        self.window.request_redraw();
    }

    /// Enables or disables the input method and places its candidate window. Cheap to call every
    /// frame.
    pub fn set_ime(&mut self, allowed: bool, area: Option<ImeArea>) {
        self.ime.update(self.window, allowed, area);
    }
}

/// The application side of the event loop.
pub trait Handler {
    /// The window exists; create the renderer here.
    fn window_ready(&mut self, _ctx: &mut Context<'_>) {}

    /// Sees every raw winit window event first. Return `true` to consume it: it is then not
    /// translated into [`InputEvent`]s. This is the hook for `egui-winit`, which wants the raw
    /// events and the window (`ctx.window().winit()`).
    fn raw_event(&mut self, _ctx: &mut Context<'_>, _event: &WindowEvent) -> bool {
        false
    }

    /// An input event in the engine's own terms.
    fn input(&mut self, ctx: &mut Context<'_>, event: InputEvent);

    /// The window should be redrawn.
    fn redraw(&mut self, ctx: &mut Context<'_>);

    /// All pending events were handled and the loop is about to sleep or spin.
    fn idle(&mut self, _ctx: &mut Context<'_>) {}

    /// The loop ended.
    fn exiting(&mut self) {}
}

struct Runner<H> {
    config: WindowConfig,
    handler: H,
    window: Option<Window>,
    translator: Option<InputTranslator>,
    ime: ImeState,
    events: Vec<InputEvent>,
    error: Option<PlatformError>,
}

impl<H: Handler> ApplicationHandler for Runner<H> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        match event_loop.create_window(self.config.attributes()) {
            Ok(inner) => {
                let window = Window::new(inner, self.config.vsync);
                self.translator = Some(InputTranslator::new(window.scale_factor()));
                let mut ctx = Context {
                    window: &window,
                    event_loop,
                    ime: &mut self.ime,
                };
                self.handler.window_ready(&mut ctx);
                self.window = Some(window);
            }
            Err(error) => {
                self.error = Some(PlatformError::Window(error.to_string()));
                event_loop.exit();
            }
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        let (Some(window), Some(translator)) = (self.window.as_ref(), self.translator.as_mut())
        else {
            return;
        };
        if window.winit().id() != window_id {
            return;
        }
        let mut ctx = Context {
            window,
            event_loop,
            ime: &mut self.ime,
        };
        let consumed = self.handler.raw_event(&mut ctx, &event);
        if matches!(event, WindowEvent::RedrawRequested) {
            if !consumed {
                self.handler.redraw(&mut ctx);
            }
            return;
        }
        // A consumed event still updates the translator's state; only its output is dropped.
        self.events.clear();
        translator.translate_filtered(&event, consumed, &mut self.events);
        for input in self.events.drain(..) {
            self.handler.input(&mut ctx, input);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let mut ctx = Context {
            window,
            event_loop,
            ime: &mut self.ime,
        };
        self.handler.idle(&mut ctx);
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        self.handler.exiting();
    }
}

/// Opens the window and runs the event loop until the handler exits it. Returns the handler so
/// the caller can read its final state. Must be called on the main thread.
pub fn run<H: Handler>(config: WindowConfig, handler: H) -> Result<H, PlatformError> {
    let event_loop = EventLoop::new().map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    let mut runner = Runner {
        config,
        handler,
        window: None,
        translator: None,
        ime: ImeState::default(),
        events: Vec::new(),
        error: None,
    };
    event_loop
        .run_app(&mut runner)
        .map_err(|e| PlatformError::EventLoop(e.to_string()))?;
    match runner.error {
        Some(error) => Err(error),
        None => Ok(runner.handler),
    }
}
