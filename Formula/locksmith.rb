class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.0"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.0/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "542ddab5ad89280aa3e8c0917f43b1b4e236f018a65b9eacded77eb2931e477a"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.0/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "e6f1db0312f4dee99f4480d0e35b7e68219c2c921faae3bfc0c0a07dabeaf0eb"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.0/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "af3a90c25c7c8fb965a74fc412c656df6baf76e6fde46d749b4193b475767762"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.0/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "9d812a1c7438957bcd71eab9741d500b10d0b88d77c33a5bd34f7e383a853a8d"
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
