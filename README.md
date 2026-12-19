<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/splash.svg">
    <img src="assets/logo-light.svg" alt="PengVIn" width="460">
  </picture>
</p>

<h1 align="center">PengVIn</h1>

<p align="center">
  The penguin supremacy
</p>

## Note

This project is NOT fully complete and is in early alpha. Bugs and problems are to be expected. Windows is not and will not be supported. Nvidia support might come later.

## Requirements

- Linux with an AVX2-capable CPU.
- AMD RDNA 1, 2, 3 or 4. All RDNA 1 cards are supported (developed and tested on Navi 12 / Radeon Pro V540).
- Git, Rustup and a C compiler.
- [Radicle](https://radicle.xyz) with a local identity (`rad auth`) and a running node (`rad node start`).

## Install

```sh
git clone https://github.com/bobcatchris/PengVIn-for-RDNA1.git
cd PengVIn-for-RDNA1
cargo build --release -p pengvin

# Prebuilt binaries are attached to releases:
# https://github.com/bobcatchris/PengVIn-for-RDNA1/releases
```

## Credits

PengVIn team
