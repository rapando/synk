# Local Mac builds of the Synk app. `make` lists the targets.
# Override any variable on the command line, e.g.
#   make mac SYNK_SERVER_URL=http://localhost:8080

SYNK_DOMAIN ?= filesynk.com
MODE ?= release
IOS_TEAM ?=
IOS_DEVICE ?=

SYNK_SERVER_URL ?= https://api.$(SYNK_DOMAIN)
SYNK_RELAY_URL ?= https://relay.$(SYNK_DOMAIN)
SYNK_PUBLIC_DOMAIN ?= $(SYNK_DOMAIN)

# Same defines as the `flutter build macos` step in .github/workflows/build.yml.
DEFINES := --dart-define=SYNK_SERVER_URL=$(SYNK_SERVER_URL) \
	--dart-define=SYNK_RELAY_URL=$(SYNK_RELAY_URL) \
	--dart-define=SYNK_PUBLIC_DOMAIN=$(SYNK_PUBLIC_DOMAIN)

.DEFAULT_GOAL := help
.PHONY: help mac mac-run mac-debug ios ios-run ios-devices doctor codegen check clean

# The connected iPhone's UDID, used when IOS_DEVICE is not passed. Set only when
# exactly one iPhone is connected. Recursive (=) so it runs only in ios recipes.
IOS_DEVICE_AUTO = $(shell cd app && flutter devices 2>/dev/null | awk -F ' • ' '$$3 ~ /^ios/ {n++; id=$$2} END{if (n==1) print id}')
IOS_DEV = $(or $(IOS_DEVICE),$(IOS_DEVICE_AUTO))
IOS_LOCAL := app/ios/Flutter/Local.xcconfig

define ios_need_device
	@if [ -z "$(IOS_DEV)" ]; then \
		echo "No single iPhone found (none connected, or more than one)."; \
		echo "Run 'make ios-devices' and pass IOS_DEVICE=<id>."; \
		exit 1; \
	fi
endef

help: ## List the targets
	@grep -E '^[a-z-]+:.*## ' $(MAKEFILE_LIST) | awk -F ':.*## ' '{printf "  %-12s %s\n", $$1, $$2}'

mac: ## Build Synk.app in MODE (default release)
	cd app && flutter build macos --$(MODE) $(DEFINES)

mac-run: ## Run the macOS app in MODE (default release)
	cd app && flutter run -d macos --$(MODE) $(DEFINES)

mac-debug: ## Run the macOS app in debug mode (not for speed tests)
	@echo "Debug build: the Rust engine is unoptimised. Do NOT use it for speed tests."
	cd app && flutter run -d macos $(DEFINES)

ios-devices: ## List connected iOS devices (copy a UDID for IOS_DEVICE=<id>)
	@cd app && flutter devices 2>/dev/null | grep -i ios || echo "No iOS device found. Plug in and unlock the iPhone, then trust this Mac."

ios: ## Build release for iPhone and install it (IOS_TEAM=<id> writes Local.xcconfig)
	@if [ -n "$(IOS_TEAM)" ]; then \
		printf 'DEVELOPMENT_TEAM=%s\nCODE_SIGN_STYLE=Automatic\n' "$(IOS_TEAM)" > $(IOS_LOCAL); \
		echo "Wrote $(IOS_LOCAL)"; \
	elif [ ! -f $(IOS_LOCAL) ]; then \
		echo "Missing $(IOS_LOCAL)."; \
		echo "Copy app/ios/Flutter/Local.xcconfig.example to Local.xcconfig and set DEVELOPMENT_TEAM,"; \
		echo "or run: make ios IOS_TEAM=<team id>"; \
		exit 1; \
	fi
	$(ios_need_device)
	cd app && flutter build ios --release $(DEFINES)
	cd app && flutter install -d $(IOS_DEV)
	@echo "First install: on the iPhone open Settings > General > VPN & Device Management and trust the developer certificate."
	@echo "Free-account builds expire after 7 days; re-run 'make ios'."

ios-run: ## Run the app on the iPhone in release mode
	$(ios_need_device)
	@echo "Release mode: debug Flutter apps cannot be launched from the iPhone home screen."
	cd app && flutter run --release -d $(IOS_DEV) $(DEFINES)

doctor: ## Check the Mac toolchain (Xcode, CocoaPods, Flutter, Rust targets, iPhone)
	@fail=0; \
	ok() { printf '  OK       %s\n' "$$1"; }; \
	miss() { printf '  MISSING  %s  (fix: %s)\n' "$$1" "$$2"; fail=1; }; \
	warn() { printf '  MISSING  %s  (optional; fix: %s)\n' "$$1" "$$2"; }; \
	xcode-select -p >/dev/null 2>&1 && ok "xcode-select: $$(xcode-select -p)" \
		|| miss "Xcode command line tools" "xcode-select --install"; \
	xcodebuild -version >/dev/null 2>&1 && ok "$$(xcodebuild -version | head -n1)" \
		|| miss "Xcode" "install Xcode from the App Store, then sudo xcode-select -s /Applications/Xcode.app"; \
	pod --version >/dev/null 2>&1 && ok "CocoaPods $$(pod --version)" \
		|| miss "CocoaPods" "brew install cocoapods"; \
	flutter --version >/dev/null 2>&1 && ok "$$(flutter --version 2>/dev/null | head -n1)" \
		|| miss "Flutter" "brew install --cask flutter"; \
	installed="$$(rustup target list --installed 2>/dev/null)"; \
	echo "$$installed" | grep -qx aarch64-apple-darwin && ok "rust target aarch64-apple-darwin" \
		|| miss "rust target aarch64-apple-darwin" "rustup target add aarch64-apple-darwin"; \
	echo "$$installed" | grep -qx aarch64-apple-ios && ok "rust target aarch64-apple-ios" \
		|| warn "rust target aarch64-apple-ios" "rustup target add aarch64-apple-ios"; \
	phone="$$(cd app && flutter devices 2>/dev/null | awk -F ' • ' '$$3 ~ /^ios/ {print $$1; exit}')"; \
	[ -n "$$phone" ] && ok "iPhone connected: $$phone" \
		|| warn "iPhone connected" "plug in and unlock the iPhone, then trust this Mac"; \
	exit $$fail

codegen: ## Regenerate the Dart <-> Rust bindings (just codegen)
	just codegen

check: ## Format check, lint and tests (just check)
	just check

clean: ## Remove Flutter and Cargo build output
	cd app && flutter clean
	cargo clean
