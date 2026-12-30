class L8s < Formula
  desc "CLI that installs Lemonnetes, and manages its people, keys, and models"
  homepage "https://github.com/lemonade-sdk/lemonnetes"
  version "0.1.0-alpha.1"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-macos-arm64"
      sha256 "16de165c3120ca543f42a2e69af664e50def887fe510c698fcffb09dd9a7380e"
    end
    on_intel do
      url "https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-macos-amd64"
      sha256 "7776b5f7187de26971658a6cf4c81b32e90d05f10609c12e766a83b145a96881"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-arm64"
      sha256 "b9c57154cf93fb7dd11f55c777b0d79be4f0834c8644b86bde657bf118106584"
    end
    on_intel do
      url "https://github.com/lemonade-sdk/lemonnetes/releases/download/v0.1.0-alpha.1/l8s-linux-amd64"
      sha256 "0f67576aaecf65b6b3ba526c22993f09401e05a5ed71caee3f221b220ad5fa65"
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
