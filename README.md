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
rad clone --scope followed --timeout 90s --signed-refs-feature-level parent rad:z2K8fticzSEZb5PF9YDFk2GHY3V3b PengVIn &&
  ./PengVIn/install.sh
```

## Credits

PengVIn team
