--!strict

--[=[
	Zap: fires and listens for each test through Zap, for the Throughput and Attack runs.
--]=]

local RunService = game:GetService("RunService")

local TESTS = { "Booleans", "Dict", "Entities", "Numbers", "Strings", "Vectors" }

local Net = (if RunService:IsServer() then require("../Vendor/zap/Server") else require("../Vendor/zap/Client")) :: any

local Fire: { [string]: (any) -> () } = {}
for _, Test in TESTS do
	Fire[Test] = Net[Test].Fire
end

return {
	Tests = TESTS,
	Fire = Fire,
	On = function(Test: string, Handler: (Player, any) -> ())
		Net[Test].SetCallback(Handler)
	end,
}
