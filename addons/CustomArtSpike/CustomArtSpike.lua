-- Filled from Lua so the spike proves both the XML and the script ran.
local f = CreateFrame("Frame")
f:RegisterEvent("PLAYER_ENTERING_WORLD")
f:SetScript("OnEvent", function()
  CustomArtSpikeFrameBody:SetText("Our own UI frame\nCustomArtSpike addon")
  CustomArtSpikeFrame:Show()
end)
