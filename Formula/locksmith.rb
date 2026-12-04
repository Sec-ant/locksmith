class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.4"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.4/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "5752be298e9e7f253ba1196b1cf942e137907d2f55e423ec6ebd742256bbcf48"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.4/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "59a12fa4a50a5a635f9d3eb671f468e845e18f3d5ae4334a2843554239e5b3a4"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.4/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "3741d1d6165214bd7f9accc6415fbfb55ad1b1458ef061b9a193c09412c85fce"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.4/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "09d24c1dc4f27659c7c79ba0abfc4b203e61c1cb673c27dd6537d80a4209e039"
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
