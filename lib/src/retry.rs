use std::{error::Error, fmt::Display};

#[derive(Debug, Clone, Copy)]
pub enum Retry<E> {
    Yes(E),
    /// Nothing was sent, because there is no connection to send it on.
    Connect(E),
    No(E),
}

impl<E> Retry<E> {
    pub fn yes(e: E) -> Retry<E> {
        Retry::Yes(e)
    }

    /// Whether this is a failure to connect that is tried again, or an error of the server that is.
    pub fn is_retried(&self, connecting_for_too_long: bool) -> bool {
        match self {
            Retry::Yes(_) => true,
            Retry::Connect(_) => !connecting_for_too_long,
            Retry::No(_) => false,
        }
    }

    pub fn no(e: E) -> Retry<E> {
        Retry::No(e)
    }

    pub fn inner(&self) -> &E {
        match self {
            Retry::Yes(e) | Retry::Connect(e) => e,
            Retry::No(e) => e,
        }
    }

    pub fn into_inner(self) -> E {
        match self {
            Retry::Yes(e) | Retry::Connect(e) => e,
            Retry::No(e) => e,
        }
    }
}

impl<E: Display> Display for Retry<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Retry::Yes(e) | Retry::Connect(e) => e.fmt(f),
            Retry::No(e) => e.fmt(f),
        }
    }
}

impl<E: Error + 'static> Error for Retry<E> {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.inner())
    }
}

impl<E> From<E> for Retry<E> {
    fn from(e: E) -> Self {
        Retry::Yes(e)
    }
}
