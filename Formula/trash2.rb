# Written by .github/formula.sh: not to be changed by hand.
class Trash2 < Formula
  desc "Put files into the recycle bin instead of deleting them"
  homepage "https://github.com/kingchenc/trash2"
  license "MIT"

  on_macos do
    on_arm do
      url "https://github.com/kingchenc/trash2/releases/download/v5.8.0/trash2-5.8.0-aarch64-apple-darwin.tar.gz"
      sha256 "d891e020adf3398dc72a09ad6a994b8bd006a51b745f02500367d3afd78eb535"
    end
    on_intel do
      url "https://github.com/kingchenc/trash2/releases/download/v5.8.0/trash2-5.8.0-x86_64-apple-darwin.tar.gz"
      sha256 "fb1e5a0614410a04ee3f93399da0718063c87c83a9e9cf71f5c01d2b0de6e236"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/kingchenc/trash2/releases/download/v5.8.0/trash2-5.8.0-aarch64-unknown-linux-musl.tar.gz"
      sha256 "faa66ca3571be05f1d3239656d670c4d79d4f11ba7420e7561e5087754e0ba74"
    end
    on_intel do
      url "https://github.com/kingchenc/trash2/releases/download/v5.8.0/trash2-5.8.0-x86_64-unknown-linux-musl.tar.gz"
      sha256 "966122b3ebc085e71c360698a3ad2dd5bf5c0c890dd8345f5ff165bfe46d722b"
    end
  end

  def install
    bin.install "trash2"
    doc.install "README.md", "LICENSES-OF-DEPENDENCIES.txt"
  end

  test do
    assert_equal "trash2 #{version}", shell_output("#{bin}/trash2 --version").strip
    assert_match "there is no such file", shell_output("#{bin}/trash2 missing 2>&1", 1)
  end
end
