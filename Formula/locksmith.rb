class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.6"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.6/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "c64f323db369f2d3e5619f218ac063418401ef4026ee4a67478ca05454428526"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.6/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "86f064b0d3aeaa65049a833c04c0fa6f2515b689950691d68999e3b22f003653"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.6/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "13376379541f175239060c9b093ad992a3ad3b8e7056f144b6d15b1e6b481419"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.6/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "2e9e2b5cbedc257777b65bd89f9441b5d499c1adf31e21aad703090f5582d30e"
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
