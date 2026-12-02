class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.2"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.2/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "477ec9b9a5a4787cda1399ff7092c41725456bac7d1aa1d5858dda2645caa7ec"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.2/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "cf4bc74bf0cc91d4a60e9daa5b5bc61f865dade8c9897cfbe65c4a91630fcd57"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.2/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "a889f81fcac0f976b834cacfce7db508b6e00c7bcb1a46e9d2f147c1f145ba4b"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.2/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "734dd9f052e6e9f3c329439b8ab917479cd3cc84932e270f18f933f85766fcfd"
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
