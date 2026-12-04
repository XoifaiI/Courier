--!strict

--[=[
	Lync: fires and listens for each test through Lync, for the Throughput and Attack runs. Its
	arrays and maps are declared with the bounds in Tests.Sizes (Most) and its text with
	Tests.MOST_TEXT, which Lync uses in its encoding, so they are deliberate headroom above what
	the pools send. A flush runs every PostSimulation.

	Return type: the Lync Library
--]=]

local RunService = game:GetService("RunService")

local Adapter = require("./Adapter")
local Tests = require("../Tests")

local Lync = require("../Vendor/lync") :: any

local Sizes = Tests.Sizes
local Byte = Lync.int(0, 255)

local Definitions: { [string]: any } = {
	Booleans = Lync.packet(Lync.array(Lync.bool(), 0, Sizes.Booleans.Most)),
	Entities = Lync.packet(Lync.array(Lync.struct(Adapter.EntityFields(Byte)), 0, Sizes.Entities.Most)),
	Strings = Lync.packet(Lync.array(Lync.str(0, Tests.MOST_TEXT), 0, Sizes.Strings.Most)),
	Numbers = Lync.packet(Lync.array(Byte, 0, Sizes.Numbers.Most)),
	Dict = Lync.packet(Lync.map(Lync.str(0, Tests.MOST_TEXT), Byte, 0, Sizes.Dict.Most)),
	Vectors = Lync.packet(Lync.array(Lync.vec3(), 0, Sizes.Vectors.Most)),
}

local Net = Lync.define("bench", Definitions)

Lync.start()
RunService.PostSimulation:Connect(function()
	Lync.flush()
end)

local Packets: { [string]: any } = {}
for Test in Definitions do
	Packets[Test] = Net[Test]
end

return Adapter.Wrap(Packets, function(_: string, Target: any): (any) -> ()
	return function(Value: any)
		Target:fireServer(Value)
	end
end, function(_: string, Target: any, Handler: (Player, any) -> ())
	Target:onServer(function(Value: any, Player: Player)
		Handler(Player, Value)
	end)
end)
