//! Sort direction shared by the request builders.

/// Sort direction for requests (ascending or descending).
#[derive(Debug, Clone, Copy)]
pub enum SortDirection {
    /// Ascending order
    ASC,
    /// Descending order
    DESC,
}

impl SortDirection {
    /// Returns the string representation for API requests.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            SortDirection::ASC => "ASC",
            SortDirection::DESC => "DESC",
        }
    }
}
