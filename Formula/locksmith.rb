class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.5"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.5/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "6f013e2f110d72d8657d9488911a4b7c73de4925319dad315b55593455d8e58a"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.5/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "954bee324af4c5e9787d08c5d285c9c3c7fb99334c8472f8c067eee99afcaf69"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.5/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "0bcf1e27c78c040a60e1b3dd2758207ad49c9220f18a382ece7344dd24382d4a"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.5/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "ab3cfa364a4986432296bfa923070ba261d18cb80e3f50f4a80aca19359ffe30"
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
