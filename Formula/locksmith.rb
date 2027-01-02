class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.7"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.7/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "5ece5947c430003af75a507c3c0b9b12f72fab426877100fa919c5b97bbe7868"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.7/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "f8485d4ee681a4adc4de65a9acf9b0e9d9d686b0dd429cd8460d1916152d7c30"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.7/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "72da9b90a5b7dfdc16d415c0d8e5621d13ee9cacc707e31e153e67a4094f5845"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.7/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "7f490f1ce7b2521afb5da801161f77cff218f3b2f69c4efc7b98a0d1c7be082a"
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
