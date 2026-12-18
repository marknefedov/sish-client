cask "sish-client" do
  version "0.2.3"
  sha256 "696fdf90bf0f852477121201b226f70e327f0e35b786f81ab70731eb6f4cbbb5"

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
