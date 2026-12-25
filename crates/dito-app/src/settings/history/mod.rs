mod actions;
mod day_list;
mod disclosure;
mod export;
mod page;
mod polish_failure;
mod row;
#[cfg(all(test, feature = "screenshots"))]
mod row_tests;
mod skeleton;
mod toolbar;
mod view;

pub use page::HistoryPage;
