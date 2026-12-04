--!strict

--[=[
	Adapter: what every library's adapter shares. An adapter gives a run one Library: the tests the
	library supports, a function that fires a test's payload from the client, and a way to listen
	for it on the server. Wrap builds that from a table of the library's own targets, one per
	test, so the tests an adapter supports are the keys of that table, in sorted order.

	Remote makes or finds the RemoteEvent of a library that sends buffers through a remote of its
	own, named for the library and the test; the server makes it and the client waits for it. The
	Attack run finds those remotes by what appears under ReplicatedStorage when the adapter loads.

	Return type: the Adapter module
	Example usage:
		return Adapter.RemoteEvents(Events)
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")

local Tests = require("../Tests")

export type Library = {
	Tests: { string },
	Fire: { [string]: (Value: any) -> () },
	On: (Test: string, Handler: (Player, any) -> ()) -> (),
}

export type Listen = "On" | "SetCallback"

type Handler = (Player, any) -> ()

local Adapter = {}

function Adapter.Wrap<Target>(
	Targets: { [string]: Target },
	Send: (Test: string, Target: Target) -> (Value: any) -> (),
	Listen: (Test: string, Target: Target, Handler: Handler) -> ()
): Library
	local Names: { string } = {}
	local Fire: { [string]: (Value: any) -> () } = {}
	for Test, Target in Targets do
		table.insert(Names, Test)
		Fire[Test] = Send(Test, Target)
	end
	table.sort(Names)
	return {
		Tests = Names,
		Fire = Fire,
		On = function(Test: string, Handler: Handler)
			Listen(Test, Targets[Test], Handler)
		end,
	}
end

function Adapter.RemoteEvents(Targets: { [string]: any }): Library
	return Adapter.Wrap(Targets, function(_: string, Target: any): (any) -> ()
		return function(Value: any)
			Target:FireServer(Value)
		end
	end, function(_: string, Target: any, Handler: Handler)
		Target.OnServerEvent:Connect(Handler)
	end)
end

function Adapter.Generated(Net: any, Listen: Listen): Library
	local Targets: { [string]: any } = {}
	for _, Test in Tests.Names do
		Targets[Test] = Net[Test]
	end
	return Adapter.Wrap(Targets, function(_: string, Target: any): (any) -> ()
		return Target.Fire
	end, function(_: string, Target: any, Handler: Handler)
		if Listen == "On" then
			Target.On(Handler)
		else
			Target.SetCallback(Handler)
		end
	end)
end

function Adapter.GeneratedFolder(Folder: Instance, Listen: Listen): Library
	local Side = if RunService:IsServer() then "Server" else "Client"
	local Module = Folder:FindFirstChild(Side)
	assert(Module and Module:IsA("ModuleScript"), `Bench: {Folder.Name} has no {Side} module`)
	return Adapter.Generated(require(Module) :: any, Listen)
end

function Adapter.Remote(Prefix: string, Test: string): RemoteEvent
	local Name = `{Prefix}{Test}`
	if RunService:IsServer() then
		local Event = Instance.new("RemoteEvent")
		Event.Name = Name
		Event.Parent = ReplicatedStorage
		return Event
	end
	return ReplicatedStorage:WaitForChild(Name) :: RemoteEvent
end

function Adapter.EntityFields(Byte: any): { [string]: any }
	local Fields: { [string]: any } = {}
	for _, Field in Tests.ENTITY_FIELDS do
		Fields[Field] = Byte
	end
	return Fields
end

return Adapter
