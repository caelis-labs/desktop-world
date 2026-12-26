# Changelog

## [0.7.6](https://github.com/caelis-labs/desktop-world/compare/v0.7.5...v0.7.6) (2026-12-26)


### Features

* add scoped desktop actions and receipt verification ([#179](https://github.com/caelis-labs/desktop-world/issues/179)) ([6ed7de7](https://github.com/caelis-labs/desktop-world/commit/6ed7de77ca9a43f7a7559a7c70cbb53ac3b18473))

## [0.7.5](https://github.com/caelis-labs/desktop-world/compare/v0.7.4...v0.7.5) (2026-12-20)


### Bug Fixes

* **linux:** use shaped X11 occlusion bounds ([#178](https://github.com/caelis-labs/desktop-world/issues/178)) ([8471874](https://github.com/caelis-labs/desktop-world/commit/847187477a24210d17a907b0caf669297be4080d))
* release OpenCode directory locks at guard drop ([#174](https://github.com/caelis-labs/desktop-world/issues/174)) ([77b32cb](https://github.com/caelis-labs/desktop-world/commit/77b32cb56b799817d94cedf2ac038bc35e6f922a))

## [0.7.4](https://github.com/caelis-labs/desktop-world/compare/v0.7.3...v0.7.4) (2026-12-19)


### Bug Fixes

* improve Linux X11 lifecycle, observation, discovery and input diagnostics ([#169](https://github.com/caelis-labs/desktop-world/issues/169)) ([ad9bf74](https://github.com/caelis-labs/desktop-world/commit/ad9bf7460dd7e66bd484dbe6dc1eceaee48edfbd))
* insert Unicode at the X11 caret with guarded spare keycodes ([#171](https://github.com/caelis-labs/desktop-world/issues/171)) ([23b31f2](https://github.com/caelis-labs/desktop-world/commit/23b31f2d09e07ae5d3af52714bc4faebc284531a))

## [0.7.3](https://github.com/caelis-labs/desktop-world/compare/v0.7.2...v0.7.3) (2026-12-18)


### Bug Fixes

* **linux:** use the verified default X11 desktop for clean launches ([#161](https://github.com/caelis-labs/desktop-world/issues/161)) ([1d03c8d](https://github.com/caelis-labs/desktop-world/commit/1d03c8d0d25fee67d3d673db003d271f4e300846))

## [0.7.2](https://github.com/caelis-labs/desktop-world/compare/v0.7.1...v0.7.2) (2026-12-12)


### Features

* **macos:** pin editor input and coordinate scripts on shared desktops ([#158](https://github.com/caelis-labs/desktop-world/issues/158)) ([ce6720e](https://github.com/caelis-labs/desktop-world/commit/ce6720eac918898982daa35d1e072ae2a05cb525))

## [0.7.1](https://github.com/caelis-labs/desktop-world/compare/v0.7.0...v0.7.1) (2026-12-11)


### Bug Fixes

* **macos:** discover running apps backed by code-sign clones ([#154](https://github.com/caelis-labs/desktop-world/issues/154)) ([2d04046](https://github.com/caelis-labs/desktop-world/commit/2d040460e8342296aedaa615fc187cb900675450))
* **macos:** route input to inset native sheets ([#157](https://github.com/caelis-labs/desktop-world/issues/157)) ([56493e7](https://github.com/caelis-labs/desktop-world/commit/56493e7cd083387e03e47964ec99b94fdb254be7))

## [0.7.0](https://github.com/caelis-labs/desktop-world/compare/v0.6.5...v0.7.0) (2026-12-01)


### ⚠ BREAKING CHANGES

* **protocol:** Programs that read list rows from structuredContent or parse the entire text block as JSON must request JSON with tools/call params._meta["dev.caelis.dtw/output"] = "json". Hosts that forward standard MCP content blocks can continue forwarding text and images as before.

### Features

* **protocol:** compact MCP lists and preserve action evidence ([#151](https://github.com/caelis-labs/desktop-world/issues/151)) ([8c6fb07](https://github.com/caelis-labs/desktop-world/commit/8c6fb07108a9e4bb83fb8f79aa261d68dbb9a5f4))

## [0.6.5](https://github.com/caelis-labs/desktop-world/compare/v0.6.4...v0.6.5) (2026-11-30)


### Bug Fixes

* **setup:** collect obsolete packages after live confirmation ([#147](https://github.com/caelis-labs/desktop-world/issues/147)) ([1790cd5](https://github.com/caelis-labs/desktop-world/commit/1790cd5304dfe12b3898f4d394f8fac121d9f3ed))

## [0.6.4](https://github.com/caelis-labs/desktop-world/compare/v0.6.3...v0.6.4) (2026-11-28)


### Features

* **dtw:** add cropped captures and simplify Windows visual input ([#141](https://github.com/caelis-labs/desktop-world/issues/141)) ([c4f6a09](https://github.com/caelis-labs/desktop-world/commit/c4f6a09d7f3048b73b381a9a0ad777a18989d868))


### Bug Fixes

* **windows:** use rings for system pointer feedback ([#143](https://github.com/caelis-labs/desktop-world/issues/143)) ([cbf89d5](https://github.com/caelis-labs/desktop-world/commit/cbf89d56b197f4e017c6a2baf38964829b419575))

## [0.6.3](https://github.com/caelis-labs/desktop-world/compare/v0.6.2...v0.6.3) (2026-11-27)


### Bug Fixes

* **macos:** reduce foreground interference during input and launch ([#139](https://github.com/caelis-labs/desktop-world/issues/139)) ([4d7d8d2](https://github.com/caelis-labs/desktop-world/commit/4d7d8d2edbafd5677f7d03f4fcf218ee2a8cdf35))

## [0.6.2](https://github.com/caelis-labs/desktop-world/compare/v0.6.1...v0.6.2) (2026-11-24)


### Bug Fixes

* **setup:** streamline agy upgrades, install docs, and Linux CI ([#137](https://github.com/caelis-labs/desktop-world/issues/137)) ([78ad2e9](https://github.com/caelis-labs/desktop-world/commit/78ad2e9a8b1a66fe73dc187ec8b07f82d4554574))

## [0.6.1](https://github.com/caelis-labs/desktop-world/compare/v0.6.0...v0.6.1) (2026-11-24)


### Features

* add strict app locators and macOS native actions ([#133](https://github.com/caelis-labs/desktop-world/issues/133)) ([7f214a2](https://github.com/caelis-labs/desktop-world/commit/7f214a21cac7229ac758317050f3f380c2ae4234))
* **macos:** show proven semantic targets without moving the real pointer ([#135](https://github.com/caelis-labs/desktop-world/issues/135)) ([e0c5ccd](https://github.com/caelis-labs/desktop-world/commit/e0c5ccd1735e0b62a2c75c5db670b5c6c29a1291))
* **setup:** prepare and resume verified Agent installations ([#136](https://github.com/caelis-labs/desktop-world/issues/136)) ([938e1b9](https://github.com/caelis-labs/desktop-world/commit/938e1b90dfff1564b987fb25cfc834449737da0a))

## [0.6.0](https://github.com/caelis-labs/desktop-world/compare/v0.5.3...v0.6.0) (2026-11-23)


### ⚠ BREAKING CHANGES

* The dtw mcp --atomic option is removed. Start dtw mcp and migrate callers to apps and exec({app, source}).

### Features

* ship native Linux X11 packages and retire atomic MCP ([#131](https://github.com/caelis-labs/desktop-world/issues/131)) ([6d58c74](https://github.com/caelis-labs/desktop-world/commit/6d58c7440536b3c597b790c667cb6f8015ffbef6))

## [0.5.3](https://github.com/caelis-labs/desktop-world/compare/v0.5.2...v0.5.3) (2026-11-19)


### Bug Fixes

* **macos:** route eligible Chrome web hover without moving the cursor ([#129](https://github.com/caelis-labs/desktop-world/issues/129)) ([28e21f4](https://github.com/caelis-labs/desktop-world/commit/28e21f41bb92fa3dfb2155f2bb1b229a32deb7cc))

## [0.5.2](https://github.com/caelis-labs/desktop-world/compare/v0.5.1...v0.5.2) (2026-11-17)


### Bug Fixes

* use direct input without desktop state restoration ([#126](https://github.com/caelis-labs/desktop-world/issues/126)) ([d2166af](https://github.com/caelis-labs/desktop-world/commit/d2166afdc63428504338fdd677b1bceb9b744718))

## [0.5.1](https://github.com/caelis-labs/desktop-world/compare/v0.5.0...v0.5.1) (2026-11-17)


### Features

* support native Pi packages and OpenCode/Grok installation ([#124](https://github.com/caelis-labs/desktop-world/issues/124)) ([a36b499](https://github.com/caelis-labs/desktop-world/commit/a36b4998a5950e9ca6054bdbb4bbb0ee56d9c6c2))

## [0.5.0](https://github.com/caelis-labs/desktop-world/compare/v0.4.2...v0.5.0) (2026-11-14)


### ⚠ BREAKING CHANGES

* hosts must load the complete matching package, refresh their connection and discover the new dtw bindings. Existing history, grants and unknown outcomes are not remapped or replayed.

### Features

* add native atomic MCP tools with a shared app contract ([#121](https://github.com/caelis-labs/desktop-world/issues/121)) ([58301d6](https://github.com/caelis-labs/desktop-world/commit/58301d602021dbc17a4385e3039b4665c5da1457))
* rename public MCP server and Skill to dtw ([c595d55](https://github.com/caelis-labs/desktop-world/commit/c595d551900566295547247e02a75f62959233f9))

## [0.4.2](https://github.com/caelis-labs/desktop-world/compare/v0.4.1...v0.4.2) (2026-11-07)


### Bug Fixes

* isolate native input failures and improve virtual cursor feedback ([#119](https://github.com/caelis-labs/desktop-world/issues/119)) ([c3f5fc7](https://github.com/caelis-labs/desktop-world/commit/c3f5fc701954f12fee7d00c6cfd6e0a216ea4f38))

## [0.4.1](https://github.com/caelis-labs/desktop-world/compare/v0.4.0...v0.4.1) (2026-11-07)


### Bug Fixes

* stabilize Windows focus and scene readback ([#117](https://github.com/caelis-labs/desktop-world/issues/117)) ([d13cbd0](https://github.com/caelis-labs/desktop-world/commit/d13cbd0e18d419ac8c2765eb46770b3bcc6e29c0))

## [0.4.0](https://github.com/caelis-labs/desktop-world/compare/v0.3.6...v0.4.0) (2026-11-07)


### ⚠ BREAKING CHANGES

* launch dtw mcp without --input-policy. Read view.kind and actionable effects acknowledgements in the app protocol.

### Features

* simplify desktop input and observation contracts ([324e962](https://github.com/caelis-labs/desktop-world/commit/324e9627f5a47fb3ee67a27e8e4728bd098c6a37))

## [0.3.6](https://github.com/caelis-labs/desktop-world/compare/v0.3.5...v0.3.6) (2026-11-07)


### Bug Fixes

* stabilize desktop input and separate observation receipts ([#110](https://github.com/caelis-labs/desktop-world/issues/110)) ([e53807c](https://github.com/caelis-labs/desktop-world/commit/e53807c6398221b56b3ef7a7424ed90e20cff8c3))

## [0.3.5](https://github.com/caelis-labs/desktop-world/compare/v0.3.4...v0.3.5) (2026-11-04)


### Features

* improve scoped app scripting and Windows native workflows ([#107](https://github.com/caelis-labs/desktop-world/issues/107)) ([e702094](https://github.com/caelis-labs/desktop-world/commit/e7020940dd56a6ee861ae756b299327333b3b3b6))

## [0.3.4](https://github.com/caelis-labs/desktop-world/compare/v0.3.3...v0.3.4) (2026-11-03)


### Bug Fixes

* restore Windows app automation parity and installation guidance ([#105](https://github.com/caelis-labs/desktop-world/issues/105)) ([b96ab49](https://github.com/caelis-labs/desktop-world/commit/b96ab49eeff27f4932fba53d19a92a333ff1611b))

## [0.3.3](https://github.com/caelis-labs/desktop-world/compare/v0.3.2...v0.3.3) (2026-11-03)


### Bug Fixes

* preserve input targets and isolate accessibility read failures ([#102](https://github.com/caelis-labs/desktop-world/issues/102)) ([a698fe2](https://github.com/caelis-labs/desktop-world/commit/a698fe2caf4e70515534af6d570798d8d0d43b6f))

## [0.3.2](https://github.com/caelis-labs/desktop-world/compare/v0.3.1...v0.3.2) (2026-11-03)


### Bug Fixes

* **macos:** restore AX compatibility and prefer independent pointer input ([#100](https://github.com/caelis-labs/desktop-world/issues/100)) ([2baf89b](https://github.com/caelis-labs/desktop-world/commit/2baf89b3aa23c2fc4e8ae5babb93893f2b191392))

## [0.3.1](https://github.com/caelis-labs/desktop-world/compare/v0.3.0...v0.3.1) (2026-11-02)


### Bug Fixes

* stabilize agent protocol and automatic package updates ([#96](https://github.com/caelis-labs/desktop-world/issues/96)) ([6a03c5f](https://github.com/caelis-labs/desktop-world/commit/6a03c5fa87884d852fc83751a506f3e57f0d7ac3))

## [0.3.0](https://github.com/caelis-labs/desktop-world/compare/v0.2.3...v0.3.0) (2026-11-02)


### ⚠ BREAKING CHANGES

* simplify app-scoped computer use to apps and exec

### Features

* simplify app-scoped computer use to apps and exec ([5134aec](https://github.com/caelis-labs/desktop-world/commit/5134aec5ec5cfcecf190ec48c732f808d4f0b1f5))

## [0.2.3](https://github.com/caelis-labs/desktop-world/compare/v0.2.2...v0.2.3) (2026-11-01)


### Features

* wait for script selector conditions without replaying input ([#92](https://github.com/caelis-labs/desktop-world/issues/92)) ([7c184be](https://github.com/caelis-labs/desktop-world/commit/7c184be8769755adc82fb1c6c2a084d7a5a6416a))


### Performance Improvements

* compact agent-visible opaque references ([#88](https://github.com/caelis-labs/desktop-world/issues/88)) ([fc485da](https://github.com/caelis-labs/desktop-world/commit/fc485da60b754ea3963a4600f894b5aa36a4956c))

## [0.2.2](https://github.com/caelis-labs/desktop-world/compare/v0.2.1...v0.2.2) (2026-11-01)


### Bug Fixes

* expire idle Windows cursor feedback ([#85](https://github.com/caelis-labs/desktop-world/issues/85)) ([6e61f4c](https://github.com/caelis-labs/desktop-world/commit/6e61f4c54a3ea4536b726f6bc87d4839fe15fb31))
* stabilize Windows desktop input and agent plugin installs ([#83](https://github.com/caelis-labs/desktop-world/issues/83)) ([1f16e6e](https://github.com/caelis-labs/desktop-world/commit/1f16e6e5fc3e28ac97a120711d72e8a8713b533d))

## [0.2.1](https://github.com/caelis-labs/desktop-world/releases/tag/v0.2.1) (2026-11-01)

### Features

* Target supported Windows client-area mouse messages without moving the shared cursor; automatically raise the target for foreground-required input.
* Keep session cursor feedback and exact target, DPI, cancellation and input-lease checks.

### Fixes

* Retain an automatically raised target in front and fit macOS captures across mixed-scale displays.
* Select the latest stable package in Agent installation prompts and download links.

The exact platform sources, GUI acceptance and retained Agent failures are in
[the release record](docs/releases/0.2.1.md) and its RELEASE.json.

## [0.2.0](https://github.com/caelis-labs/desktop-world/releases/tag/v0.2.0) (2026-11-01)

* Ship the standard MCP and Agent Skill rewrite for macOS arm64 and Windows x64,
  including native desktop actions, bounded discovery, inspectable receipts and
  session cursor feedback. See [the release scope](docs/releases/0.2.0.md).

## [0.1.3](https://github.com/caelis-labs/desktop-world/compare/v0.1.2...v0.1.3) (2026-10-25)


### Bug Fixes

* repair CUA input and simplify browser workflows and approval ([#47](https://github.com/caelis-labs/desktop-world/issues/47)) ([8fe6910](https://github.com/caelis-labs/desktop-world/commit/8fe69107db4a7a37b2b3cb093a7d183f33daeecb))

## [0.1.2](https://github.com/caelis-labs/desktop-world/compare/v0.1.1...v0.1.2) (2026-10-20)


### Bug Fixes

* align click contracts with CUA 0.37.0 ([#43](https://github.com/caelis-labs/desktop-world/issues/43)) ([d455eb9](https://github.com/caelis-labs/desktop-world/commit/d455eb9353d9d60c5d3de8358b3f5f2ec041a0d2))

## [0.1.1](https://github.com/caelis-labs/desktop-world/compare/v0.1.0...v0.1.1) (2026-10-20)


### Features

* document Agent installation and automate DTW releases ([a60710f](https://github.com/caelis-labs/desktop-world/commit/a60710f8d264aa85e16e71d0686a22810a6c3a86))
* **skills:** optimize desktop-world skill description and SOP structure ([#38](https://github.com/caelis-labs/desktop-world/issues/38)) ([e6e4a2a](https://github.com/caelis-labs/desktop-world/commit/e6e4a2a3ec86453e8d1b4ecf3ff440ee47a3e5cd))
