class Locksmith < Formula
  desc "Merge, converge, repair, validate, and inspect pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.6.2"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.2/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "31cafcbbd4c45c74055929738d8de345a7853e0cb30c26fbad834c32a32d7211"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.2/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "0b0ecc8c7ac2c7d04785eb6cc69dba1b3e3ccfb6412e4d1af9985b3fd848d559"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.2/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "81a69e1de372583cc4af3f5ca64b784ba174bef15d25812b2b0d084f4d481aa7"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.6.2/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "ef67c57f916420c867339a244aa71eda446f9a10f555830b94406b158472b5ed"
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
