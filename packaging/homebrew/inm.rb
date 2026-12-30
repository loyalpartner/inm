# Copy this into <your-tap-repo>/Formula/inm.rb (class name must match the
# filename in PascalCase — Inm for inm.rb).
#
# 🔴 Bump `url`/`sha256` by hand for each new release. Nothing in release.yml
# renders this the way it does packaging/aur/PKGBUILD.template, so it goes
# stale silently — it sat on v0.1.0 through two releases before anyone
# noticed, meaning `brew install` was shipping code two versions old.
#
# Use the same GitHub source archive and sha256 as the AUR package.
class Inm < Formula
  desc "Remote desktop client for VNC, Windows RDP and Incus SPICE"
  homepage "https://github.com/loyalpartner/inm"
  url "https://github.com/loyalpartner/inm/archive/refs/tags/v0.6.0.tar.gz"
  sha256 "f02ecfa184005f10621c94d93fed37340a5a5e5dd3c80f9a488fe2274c384af2"
  license "MIT"

  depends_on "cmake" => :build
  depends_on "pkg-config" => :build
  depends_on "rust" => :build
  depends_on "spice-gtk"

  def install
    # Homebrew's spice-gtk .pc file isn't on the default pkg-config search
    # path, and its own prefix differs between Intel (/usr/local) and Apple
    # Silicon (/opt/homebrew) — asking the spice-gtk Formula for its own
    # opt_lib is the portable way to point at it instead of hardcoding either
    # prefix, unlike the manual `PKG_CONFIG_PATH=/opt/homebrew/...` in the
    # project's own README (written for Apple Silicon only).
    ENV.prepend_path "PKG_CONFIG_PATH", Formula["spice-gtk"].opt_lib/"pkgconfig"
    system "cargo", "install", *std_cargo_args
  end

  def caveats
    <<~EOS
      inm reuses the `incus` CLI's own configuration and credentials — it
      doesn't ask for its own. Run `incus remote add` first if you haven't:
        brew install incus
        incus remote add <name> https://<host>:8443
    EOS
  end

  test do
    # No CLI flags exist (it's a GUI app, `main()` just opens a window), so
    # there's nothing headless to actually exercise here — this only checks
    # the binary got installed and is executable, same as most GUI-only
    # formulas' tests.
    assert_predicate bin/"inm", :exist?
  end
end
