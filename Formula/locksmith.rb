class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.3"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.3/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "07b73863a707f3f0927a75efc8aabadeb465d22e514ca1e8bd0891bc646fcf27"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.3/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "8be38d08e52be023f426416ce9467d0079c5f2e985b6a227160d0a97a8c84f81"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.3/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "d39e3a08c2c615000ee3bfd5e04afb68a9100d67cba788f573835edde6d328c4"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.3/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "24715fb2a70c4513d50aabecc7d7f96a05914991f652a3702c4043984ec77b5b"
    end
  end

  def install
    bin.install "locksmith"
    generate_completions_from_executable(bin/"locksmith", "completions")
    (man1/"locksmith.1").write Utils.safe_popen_read(bin/"locksmith", "man")
  end

  test do
    (testpath/"lock.yaml").write("lockfileVersion: '9.0'\n\nimporters:\n  .: {}\n")
    assert_equal (testpath/"lock.yaml").read, shell_output("#{bin}/locksmith merge lock.yaml lock.yaml lock.yaml")
  end
end
