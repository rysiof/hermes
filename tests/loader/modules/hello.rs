//! The smallest useful app.
#![no_std]
#![no_main]

fn main() {
    hermes_user::uprintln!("hello from a loaded app, thread {}", hermes_user::thread_id());
    hermes_user::exit(7);
}

hermes_user::app!(name = "hello", stack = 8192, priority = 12, main);
