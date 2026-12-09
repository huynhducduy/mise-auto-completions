class MiseAutoCompletions < Formula
  desc "Activate version-aware shell completions for tools selected by mise"
  homepage "https://github.com/huynhducduy/mise-auto-completions"
  url "https://github.com/huynhducduy/mise-auto-completions/archive/refs/tags/v0.2.0.tar.gz"
  sha256 "7785d1fd445756d0724bea68788488f9bb0486b0552885792d2e74fe12fecf50"
  license "MIT"
  head "https://github.com/huynhducduy/mise-auto-completions.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
  end

  def caveats
    <<~EOS
      Add one line to your shell startup file, after your existing `mise activate` line:

        zsh   (~/.zshrc):                    eval "$(mise-auto-completions activate zsh)"
        bash  (~/.bashrc):                   eval "$(mise-auto-completions activate bash)"
        fish  (~/.config/fish/config.fish):  mise-auto-completions activate fish | source

      mise itself must be installed and on PATH.
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/mise-auto-completions --version") unless build.head?
    assert_match "zsh", shell_output("#{bin}/mise-auto-completions activate zsh")
    system bin/"mise-auto-completions", "registry", "check"
  end
end
