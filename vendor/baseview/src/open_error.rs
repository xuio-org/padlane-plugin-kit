//! PATCH: opening a window can fail.

use std::error::Error;
use std::fmt;

/// Why a window did not open. Nothing of it is left then; opening again later may succeed.
#[derive(Debug)]
pub enum OpenError {
    /// The parent handle is not one of this platform.
    UnsupportedParent,
    /// The system refused the window.
    Window(String),
    /// There is no usable OpenGL.
    #[cfg(feature = "opengl")]
    OpenGl(crate::gl::GlError),
    /// The application's build closure failed.
    Build(String),
    /// The application's build closure panicked.
    BuildPanicked,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::UnsupportedParent => write!(f, "unsupported parent window handle"),
            OpenError::Window(reason) => write!(f, "could not create the window: {}", reason),
            #[cfg(feature = "opengl")]
            OpenError::OpenGl(e) => write!(f, "could not create the OpenGL context: {:?}", e),
            OpenError::Build(reason) => write!(f, "could not set up the window: {}", reason),
            OpenError::BuildPanicked => write!(f, "setting up the window panicked"),
        }
    }
}

impl Error for OpenError {}
