.PHONY: all build install setup-signing test lint fmt

# Local code-signing identity made by `make setup-signing` (macOS only).
SIGN_ID := __name__ local
# Where `cargo install` puts binaries.
BIN := $(or $(CARGO_INSTALL_ROOT),$(CARGO_HOME),$(HOME)/.cargo)/bin

all: build

build:
	cargo build --locked --release

# The identity is self-signed, so macOS lists it as untrusted and
# `find-identity -v` hides it; look without -v. codesign signs with it
# all the same. Linux has no signing step.
install:
	cargo install --locked --path crates/__name__-cli
	cargo install --locked --path crates/__name__-mcp
	@if [ "$$(uname -s)" != Darwin ]; then \
		echo "Installed __name__ and __name__-mcp (signing is macOS only)."; \
	elif security find-identity -p codesigning 2>/dev/null | grep -q "\"$(SIGN_ID)\""; then \
		if codesign --force --sign "$(SIGN_ID)" "$(BIN)/__name__" "$(BIN)/__name__-mcp"; then \
			echo "Signed __name__ and __name__-mcp with \"$(SIGN_ID)\"."; \
		else \
			echo "Warning: installed, but could not sign (is the login keychain locked?). macOS may ask for keychain access again."; \
		fi; \
	else \
		echo "Not signed: run 'make setup-signing' once so macOS stops re-asking for keychain access."; \
	fi

setup-signing:
	./scripts/setup-signing.sh

test: lint
	cargo test --locked --workspace

lint:
	cargo fmt --all -- --check
	cargo clippy --locked --workspace --all-targets -- -D warnings

fmt:
	cargo fmt --all
