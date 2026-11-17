# Changelog

## [0.4.0](https://github.com/rapando/synk/compare/v0.3.2...v0.4.0) (2026-11-17)


### Features

* iPhone builds, native-style UI, rename on send, QR linking, admin delete and transfer log ([#24](https://github.com/rapando/synk/issues/24)) ([b922836](https://github.com/rapando/synk/commit/b9228368e87cf7b80c3824c4dd4259a9b64d4fa9))
* redesign the download page and the admin dashboard ([#22](https://github.com/rapando/synk/issues/22)) ([3051aa5](https://github.com/rapando/synk/commit/3051aa5cc3880672ebfc3f20a9f99cfa340c6c32))

## [0.3.2](https://github.com/rapando/synk/compare/v0.3.1...v0.3.2) (2026-11-16)


### Bug Fixes

* **deploy:** use BBR congestion control for Caddy and synk-server ([#20](https://github.com/rapando/synk/issues/20)) ([5b52170](https://github.com/rapando/synk/commit/5b52170875e21e0a53091c4db7b66a718c8fe133))

## [0.3.1](https://github.com/rapando/synk/compare/v0.3.0...v0.3.1) (2026-11-15)


### Bug Fixes

* **ci:** pass secrets to the release's server deploy ([05a9b00](https://github.com/rapando/synk/commit/05a9b00ddb1fc8f0f55acd59c1ae737ef4c09113))
* **macos:** store the device key where an unsigned build can write it ([027e54b](https://github.com/rapando/synk/commit/027e54be6a354bafbb2809433d85db53a4fb4397))

## [0.3.0](https://github.com/rapando/synk/compare/v0.2.1...v0.3.0) (2026-11-15)


### Features

* **brand:** add the two-way bubble logo and use it for every icon ([#13](https://github.com/rapando/synk/issues/13)) ([2868367](https://github.com/rapando/synk/commit/2868367bbf939f52c248110593e6004457b1ee0e))
* download site and GitHub Actions server deploys ([63dca5c](https://github.com/rapando/synk/commit/63dca5c8f32508b2f606d7d3871cc8891af3c135))
* require admin approval for new accounts and add an admin dashboard ([7ec9038](https://github.com/rapando/synk/commit/7ec9038c4f1db181498ffc7714382e56ad27a195))


### Bug Fixes

* **ci:** give release apps the server address and add the first deployment guide ([06f8219](https://github.com/rapando/synk/commit/06f821970732ad907dcfc187b5cc73ccde48844b))
* **ci:** pull the server image from ghcr.io instead of streaming it over SSH ([6d8f666](https://github.com/rapando/synk/commit/6d8f66632f49b9c63f6d4b2c5b34334bbff1e153))

## [0.2.1](https://github.com/rapando/synk/compare/v0.2.0...v0.2.1) (2026-11-15)


### Bug Fixes

* **app:** end-to-end tests and fixes from the first local test run ([3ae93b1](https://github.com/rapando/synk/commit/3ae93b131186294a35be2e80a1e1fbb5ce06ab5a))
* close follow-up security review findings ([84ea50b](https://github.com/rapando/synk/commit/84ea50bdaac8f25bd3117196ed8533f324b864c2))

## [0.2.0](https://github.com/rapando/synk/compare/v0.1.0...v0.2.0) (2026-11-14)


### Features

* initial Synk app and server ([cda01f6](https://github.com/rapando/synk/commit/cda01f6cbb3cf2b43b50632e32b178d8d91b0c95))


### Bug Fixes

* **engine:** dial a peer's newer address instead of waiting out a stuck dial ([99adac0](https://github.com/rapando/synk/commit/99adac052736c482a64f78b20a68353c7f55c271))
* **engine:** keep sends on transient errors and both handshakes on simultaneous dials ([d8ca35d](https://github.com/rapando/synk/commit/d8ca35dc9a35c62164dad152d0d60b2f1f8e7ee2))
