--!strict

--[=[
	ByteNet: fires and listens for each test through ByteNet, for the Throughput and Attack runs.
	ByteNet has no Dict or Strings test, so those are skipped. The client waits for the namespace
	the server replicates before it defines its own packets.

	Return type: the ByteNet Library
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")

local Adapter = require("./Adapter")

local ByteNet = require("../Vendor/bytenet") :: any

if not RunService:IsServer() then
	ReplicatedStorage:WaitForChild("BytenetStorage"):WaitForChild("Bench")
end

local Packets: { [string]: any } = ByteNet.defineNamespace("Bench", function()
	local Entity = ByteNet.struct(Adapter.EntityFields(ByteNet.uint8))
	return {
		Booleans = ByteNet.definePacket({ value = ByteNet.array(ByteNet.bool) }),
		Entities = ByteNet.definePacket({ value = ByteNet.array(Entity) }),
		Numbers = ByteNet.definePacket({ value = ByteNet.array(ByteNet.uint8) }),
		Vectors = ByteNet.definePacket({ value = ByteNet.array(ByteNet.vec3) }),
	}
end)

return Adapter.Wrap(Packets, function(_: string, Target: any): (any) -> ()
	return Target.send
end, function(_: string, Target: any, Handler: (Player, any) -> ())
	Target.listen(function(Value: any, Player: Player)
		Handler(Player, Value)
	end)
end)
