class Locksmith < Formula
  desc "Merge, repair, and converge pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.0"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.0/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "c56dd03943669b45ca0f969810fbf3248aed473feb813dbe4d031e4b6323c867"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.0/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "a0e313e0eefeee41f12cdc965cf4449ae4dee2b870f175e384cf8a4c49880924"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.0/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "9708fcb9b557608d5e66bf68cb3615f61e72ad27fb177c1788eedee57578db7c"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.0/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "eb9ad926713bcb986594a44c6a188a215bbf4f90fac876b0b8fbba341fe05d34"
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
