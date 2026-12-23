//! The window: configuration and a cheap, clonable handle over winit's window.

use std::sync::Arc;

use winit::dpi::{LogicalSize, PhysicalSize, Size};
use winit::raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use winit::window::WindowAttributes;

/// How the window is created.
#[derive(Clone, Debug)]
pub struct WindowConfig {
    /// Title bar text.
    pub title: String,
    /// Initial content size in logical points.
    pub logical_size: (f64, f64),
    /// Initial content size in physical pixels, whatever the display's scale; with `Some` it
    /// replaces [`WindowConfig::logical_size`].
    pub physical_size: Option<(u32, u32)>,
    /// Smallest content size the user can resize to, in logical points.
    pub min_logical_size: Option<(f64, f64)>,
    /// Whether the user can resize the window.
    pub resizable: bool,
    /// Whether the window has a title bar and border.
    pub decorations: bool,
    /// Whether presentation waits for the display's vertical blank. The window only carries the
    /// setting; the renderer applies it when it configures its surface.
    pub vsync: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            title: "ParvaMachina".to_owned(),
            logical_size: (1280.0, 720.0),
            physical_size: None,
            min_logical_size: None,
            resizable: true,
            decorations: true,
            vsync: true,
        }
    }
}

impl WindowConfig {
    pub(crate) fn attributes(&self) -> WindowAttributes {
        let size: Size = match self.physical_size {
            Some((width, height)) => PhysicalSize::new(width, height).into(),
            None => LogicalSize::new(self.logical_size.0, self.logical_size.1).into(),
        };
        let mut attributes = winit::window::Window::default_attributes()
            .with_title(self.title.clone())
            .with_inner_size(size)
            .with_resizable(self.resizable)
            .with_decorations(self.decorations);
        if let Some((w, h)) = self.min_logical_size {
            attributes = attributes.with_min_inner_size(LogicalSize::new(w, h));
        }
        attributes
    }
}

/// A window. Cloning shares the same underlying window; the handle also implements the raw
/// window and display handle traits, so a renderer can create its surface from a clone.
#[derive(Clone)]
pub struct Window {
    inner: Arc<winit::window::Window>,
    vsync: bool,
}

impl Window {
    pub(crate) fn new(inner: winit::window::Window, vsync: bool) -> Self {
        Self {
            inner: Arc::new(inner),
            vsync,
        }
    }

    /// The underlying winit window, for libraries that take one (`egui-winit`).
    pub fn winit(&self) -> &winit::window::Window {
        &self.inner
    }

    /// Content size in physical pixels.
    pub fn size(&self) -> (u32, u32) {
        let PhysicalSize { width, height } = self.inner.inner_size();
        (width, height)
    }

    /// Physical pixels per logical point.
    pub fn scale_factor(&self) -> f64 {
        self.inner.scale_factor()
    }

    /// Content size in logical points.
    pub fn logical_size(&self) -> (f64, f64) {
        let (w, h) = self.size();
        let scale = self.scale_factor();
        (f64::from(w) / scale, f64::from(h) / scale)
    }

    /// Whether the renderer should wait for the vertical blank.
    pub fn vsync(&self) -> bool {
        self.vsync
    }

    /// Asks for a `redraw` callback.
    pub fn request_redraw(&self) {
        self.inner.request_redraw();
    }

    /// Tells the windowing system a present is about to happen (call right before presenting).
    pub fn pre_present_notify(&self) {
        self.inner.pre_present_notify();
    }

    /// Changes the title bar text.
    pub fn set_title(&self, title: &str) {
        self.inner.set_title(title);
    }

    /// Shows or hides the mouse cursor over the window.
    pub fn set_cursor_visible(&self, visible: bool) {
        self.inner.set_cursor_visible(visible);
    }
}

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        self.inner.window_handle()
    }
}

impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        self.inner.display_handle()
    }
}
