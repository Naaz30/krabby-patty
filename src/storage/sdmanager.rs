use std::fs;

/// Where the card appears once it is mounted
pub const MOUNT_POINT: &str = "/sdcard";

/// File types the reader will treat as books.
const BOOK_EXTENSIONS: [&str; 2] = ["epub", "txt"];

/// True if the file name ends in one of the book extensions (any capitalization).
fn is_book(name: &str) -> bool {
    match name.rsplit_once('.') {
        Some((_, ext)) => BOOK_EXTENSIONS.iter().any(|b| ext.eq_ignore_ascii_case(b)),
        None => false,
    }
}

/// Returns the names of all books in the top folder of the card.
/// An error means the card could not be read, for example if it is not mounted.
pub fn list_books() -> std::io::Result<Vec<String>> {
    let mut books = Vec::new();
    for entry in fs::read_dir(MOUNT_POINT)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Skip folders and hidden files
        if entry.file_type()?.is_file() && !name.starts_with('.') && is_book(&name) {
            books.push(name);
        }
    }
    books.sort();
    Ok(books)
}