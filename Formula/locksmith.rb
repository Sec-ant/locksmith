class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.4"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.4/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "a4afbf9b8bdada4c8007e2e3ef9fc1e645cde67e6e0015c815a3e3073d67ba8c"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.4/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "8e9f8a3cb2f9cb08cf2454a742ea3ad30265e92badc590ee5131428c53595ba0"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.4/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "dad63602d1be3dd2c98ff4c2ca08a572129ef4d3c9a08d4970d4384bb3062506"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.4/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "7b5807a9e73d40ac919fa8bd2653470a013f983a0217e5c8498b526544099e7e"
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
