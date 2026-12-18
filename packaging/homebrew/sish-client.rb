cask "sish-client" do
  version "0.2.4"
  sha256 "268b3e787d842980ef2ec56abd82f02a165e87bd0cae3a1f6d93e9d36da1bb6f"

  url "https://github.com/marknefedov/sish-client/releases/download/v#{version}/sish-client-macos-arm64.dmg"
  name "sish-client"
  desc "Native GPUI + russh menubar daemon for managing sish SSH reverse tunnels"
  homepage "https://github.com/marknefedov/sish-client"

  livecheck do
    url :url
    strategy :github_latest
  end

  auto_updates true
  depends_on macos: ">= :sonoma"
  depends_on arch: :arm64

  app "sish-client.app"

  zap trash: [
    "~/Library/Application Support/sish-client",
    "~/Library/Preferences/com.marknefedov.sish-client.plist",
    "~/Library/Caches/com.marknefedov.sish-client",
  ]
end
