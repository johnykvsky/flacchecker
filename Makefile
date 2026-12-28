# Installs for the current user by default. For everyone:
#   make build && sudo make install PREFIX=/usr/local
PREFIX ?= $(HOME)/.local
BIN     = target/release/flac-checker
SHARE   = $(DESTDIR)$(PREFIX)/share
FILE   ?=

.DEFAULT_GOAL := help
.PHONY: help run build test lint fmt check install uninstall refresh clean

help: ## Show this list
	@awk -F ':.*## ' '/^[a-z]+:.*## / {printf "  make %-10s %s\n", $$1, $$2}' $(MAKEFILE_LIST)

run: ## Build and start (make run FILE=album)
	cargo run --release -- $(if $(FILE),"$(FILE)")

build: ## Build the optimised app
	cargo build --release --locked

test: ## Run all tests
	cargo test --workspace --locked

lint: ## Check formatting and common mistakes
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings

fmt: ## Format the code
	cargo fmt --all

check: lint test ## What CI runs: do this before a push

# Doesn't build by itself, so that "sudo make install" never runs cargo as root.
install: ## Install the built app, menu entry and icon
	@test -x $(BIN) || { echo "Run 'make build' first."; exit 1; }
	install -Dm755 $(BIN) "$(DESTDIR)$(PREFIX)/bin/flac-checker"
	install -Dm644 data/flac-checker.svg "$(SHARE)/icons/hicolor/scalable/apps/flac-checker.svg"
	install -d "$(SHARE)/applications"
	sed 's|^Exec=flac-checker|Exec=$(PREFIX)/bin/flac-checker|' data/flac-checker.desktop > "$(SHARE)/applications/flac-checker.desktop"
	@$(MAKE) --no-print-directory refresh

uninstall: ## Remove what install added (settings are kept)
	rm -f "$(DESTDIR)$(PREFIX)/bin/flac-checker" "$(SHARE)/applications/flac-checker.desktop" \
	  "$(SHARE)/icons/hicolor/scalable/apps/flac-checker.svg"
	@$(MAKE) --no-print-directory refresh

# Tells the desktop about the change. Skipped for staged installs. An icon cache
# is only updated if there is one: a new one would hide icons added later.
refresh:
	@if [ -z "$(DESTDIR)" ]; then \
	  update-desktop-database -q "$(SHARE)/applications" 2>/dev/null; \
	  if [ -f "$(SHARE)/icons/hicolor/icon-theme.cache" ]; then gtk-update-icon-cache -qtf "$(SHARE)/icons/hicolor"; fi; \
	  touch "$(SHARE)/icons/hicolor" 2>/dev/null; \
	fi; true

clean: ## Delete build files (target/)
	cargo clean
