class L8s < Formula
  desc "CLI that installs Lemonnetes, and manages its people, keys, and models"
  homepage "https://github.com/lemonade-sdk/lemonnetes"
  version "${version}"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "${url}/l8s-macos-arm64"
      sha256 "${macos_arm64}"
    end
    on_intel do
      url "${url}/l8s-macos-amd64"
      sha256 "${macos_amd64}"
    end
  end

  on_linux do
    on_arm do
      url "${url}/l8s-linux-aarch64"
      sha256 "${linux_aarch64}"
    end
    on_intel do
      url "${url}/l8s-linux-x86_64"
      sha256 "${linux_x86_64}"
    end
  end

  def install
    bin.install Dir["l8s-*"].first => "l8s"
    # A downloaded file isn't executable, and Homebrew sets the modes only after this runs it.
    (bin/"l8s").chmod 0755
    generate_completions_from_executable(bin/"l8s", "completions")
    (man1/"l8s.1").write Utils.safe_popen_read(bin/"l8s", "man")
  end

  test do
    assert_equal "l8s #{version}", shell_output("#{bin}/l8s --version").strip
  end
end
