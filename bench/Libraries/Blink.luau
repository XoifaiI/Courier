--!strict

--[=[
	Blink: fires and listens for each test through Blink, for the Throughput and Attack runs.
--]=]

local RunService = game:GetService("RunService")

local TESTS = { "Booleans", "Dict", "Entities", "Numbers", "Strings", "Vectors" }

local Net = (
	if RunService:IsServer() then require("../Vendor/blink/Server") else require("../Vendor/blink/Client")
) :: any

local Fire: { [string]: (any) -> () } = {}
for _, Test in TESTS do
	Fire[Test] = Net[Test].Fire
end

return {
	Tests = TESTS,
	Fire = Fire,
	On = function(Test: string, Handler: (Player, any) -> ())
		Net[Test].On(Handler)
	end,
}
