--!strict

--[=[
	Roblox: fires and listens for each test through the engine's own RemoteEvents, one per test,
	for the Throughput and Attack runs. The values go as they are, with no encoding.

	Return type: the Roblox Library
--]=]

local Adapter = require("./Adapter")
local Tests = require("../Tests")

local Remotes: { [string]: RemoteEvent } = {}
for _, Test in Tests.Names do
	Remotes[Test] = Adapter.Remote("Roblox", Test)
end

return Adapter.RemoteEvents(Remotes)
