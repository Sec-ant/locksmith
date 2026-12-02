class Locksmith < Formula
  desc "Merge, repair, and converge pnpm lockfiles"
  homepage "https://github.com/Sec-ant/locksmith"
  version "0.5.1"

  on_macos do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.1/locksmith-aarch64-apple-darwin.tar.gz"
      sha256 "72f3b04075c516b48b970803b227fd186aa06a5e1c0e72c3340c99fc483470d8"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.1/locksmith-x86_64-apple-darwin.tar.gz"
      sha256 "c9a46062242398972f3ad91968ae97dedc5d0e40e17178da78fa509992fca5fe"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.1/locksmith-aarch64-unknown-linux-gnu.tar.gz"
      sha256 "3338b9a702144bcfec2fbbc53c83b9fd94aa2ccbd7430e79d7bee45949a3f6dd"
    end

    on_intel do
      url "https://github.com/Sec-ant/locksmith/releases/download/v0.5.1/locksmith-x86_64-unknown-linux-gnu.tar.gz"
      sha256 "e0368943ee9fd9ed472bfcbd649ebe25837e1f327348e89e712706ce41f4ea9f"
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
