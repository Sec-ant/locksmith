class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.6"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.6/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "902f5ac71ef999078097bcb0051749258fe5e981556a2509498ab940f4c95899"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.6/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "4217784d8021c9b9b6d728bd0e08fbc324ca8560e369d255b1144ecf758aa709"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.6/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "754d1e9371fe7dcb6eb7b1d5f2040b34cfcbeb02d7edb7cae63f236178f87db3"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.6/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "5001664292ea31a01dcd5d818cfecded36fae5d7a6d021fbee34f8289556f6ac"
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
