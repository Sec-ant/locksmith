class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.3"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.3/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "57c8c9ed009dd79a725c77d4fb257dc7ced889df40641b7f6bd5ef729b125f6e"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.3/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "59312e9308b40ebf122a8cba61008da3a357c6e82399f1b20e249bffa2ef5fb4"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.3/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "ffc8ba450636325ba29f5411b1a6aefd8057ba39403887f6ec9335faa43b4b6b"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.3/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "a5ba8291f86dad4d815c8f5b70889f5c748b4e91dcc087a64fe18ad35df5df66"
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
