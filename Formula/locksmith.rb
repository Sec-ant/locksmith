class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.5"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.5/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "4ddbdb296bff6be8a4d932160c449764debd354a27406a3de42d0fc3ef454caa"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.5/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "388ebf61e13e8c34d305d00375c601417fbcb02e32c602e2821a416dd569b697"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.5/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "da22cfca10151e057b640366afc89febe414b682aae66f426e3d51dc6de2ce90"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.5/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "f7991f8b6beb7cd759b65a8a5dfc719caae981d4cf8b2b0bb65ebb9a77a87220"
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
