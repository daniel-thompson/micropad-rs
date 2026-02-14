build :
    cargo build --release --target=thumbv8m.main-none-eabihf

flash :
    cargo run --release --target=thumbv8m.main-none-eabihf
