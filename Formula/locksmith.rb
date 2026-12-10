class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.1"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.1/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "d6a8cef2afd5ff573d81c9dd380fee96b2aa921b71cdb36ca88931ed3a9fe134"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.1/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "67068aba37cf7494436d1ec82482fdb33f174bf1a50be66edd7d462b74fcbafb"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.1/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "fdfab0297e0a6c64fa05fa16f930d086313af754f5815a691ac84fc8dc09e5b5"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.1/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "051b33fc6432c1924eb55e66830d443d3cefdd187e8666e4bc4959d431af840b"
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
