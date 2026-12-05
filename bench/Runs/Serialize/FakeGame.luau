--!strict

--[=[
	FakeGame: stand-ins for the engine services a generated networking module uses (game:GetService,
	Instance.new and _G), so one script can load a library's client and server modules together
	and pass frames between them with no remote. A world holds one such pair. A client's
	FireServer keeps its arguments as the world's last frame, Flush runs what the client connected
	to Heartbeat (where these libraries send), and Receive hands the last frame to the server's
	OnServerEvent handlers. What the server sends to clients is dropped.

	serialize.sh puts a line after each copied module's pragmas that takes game, Instance and _G from
	Current, so a copy is required through Load, which sets the world and side. Each side gets its
	own game, so RunService answers for the side that loaded; ReplicatedStorage and Players are
	shared. Every module gets an empty _G, so a library's guard against being loaded twice sees
	nothing.

	Return type: the FakeGame module
	Example usage:
		local World = FakeGame.New()
		local Server = FakeGame.Load(World, "Server", Copies.Server)
		local Client = FakeGame.Load(World, "Client", Copies.Client)
		Client.Hit.Fire(Value)
		FakeGame.Flush(World)
		FakeGame.Receive(World)
--]=]

export type Side = "Client" | "Server"

type Handler = (...any) -> ...any

type Signal = {
	Handlers: { Handler },
	Connect: (self: Signal, Handler: Handler) -> Connection,
	Once: (self: Signal, Handler: Handler) -> Connection,
}

type Connection = {
	Connected: boolean,
	Disconnect: (self: Connection) -> (),
}

type Frame = {
	Remote: FakeInstance,
	Arguments: { n: number, [number]: any },
}

export type World = {
	Instances: { FakeInstance },
	Shared: { [string]: FakeInstance },
	Games: { [Side]: FakeInstance },
	Player: FakeInstance,
	LastFrame: Frame?,
}

type FakeInstance = {
	ClassName: string,
	Name: string,
	Parent: FakeInstance?,
	World: World,
	Side: Side?,
	Attributes: { [string]: any },
	[string]: any,
}

local SIGNALS_OF: { [string]: { string } } = {
	RemoteEvent = { "OnServerEvent", "OnClientEvent" },
	UnreliableRemoteEvent = { "OnServerEvent", "OnClientEvent" },
	RunService = { "Heartbeat", "PreSimulation", "PostSimulation", "PreRender", "RenderStepped", "Stepped" },
	Players = { "PlayerAdded", "PlayerRemoving" },
}

local SIDES: { Side } = { "Client", "Server" }

local Entered: { World: World, Side: Side }? = nil

local FakeGame = {}

local Signals = {}
Signals.__index = Signals

local function NewSignal(): Signal
	return setmetatable({ Handlers = {} }, Signals) :: any
end

function Signals.Connect(self: Signal, Handler: Handler): Connection
	table.insert(self.Handlers, Handler)
	return {
		Connected = true,
		Disconnect = function(Connection: Connection)
			Connection.Connected = false
			local Index = table.find(self.Handlers, Handler)
			if Index then
				table.remove(self.Handlers, Index)
			end
		end,
	}
end

function Signals.Once(_: Signal, _: Handler): Connection
	error("FakeGame: a library called Signal:Once, which the stand-ins do not have; add it to FakeGame", 2)
end

local Instances = {}

Instances.__index = function(self: FakeInstance, Key: string): any
	local Method = Instances[Key]
	if Method then
		return Method
	end
	if Key == "Parent" then
		return nil
	end
	error(`FakeGame: a library read {self.ClassName}.{Key}, which the stand-ins do not have; add it to FakeGame`, 2)
end

local function NewInstance(World: World, ClassName: string, Side: Side?): FakeInstance
	local Made: FakeInstance = {
		ClassName = ClassName,
		Name = ClassName,
		Parent = nil,
		World = World,
		Side = Side,
		Attributes = {},
		Archivable = true,
	}
	local Signals: { string } = SIGNALS_OF[ClassName] or {}
	for _, Name in Signals do
		Made[Name] = NewSignal()
	end
	setmetatable(Made :: any, Instances)
	table.insert(World.Instances, Made)
	return Made
end

function Instances.FindFirstChild(self: FakeInstance, Name: string): FakeInstance?
	for _, Child in self.World.Instances do
		if Child.Parent == self and Child.Name == Name then
			return Child
		end
	end
	return nil
end

function Instances.WaitForChild(self: FakeInstance, Name: string, Timeout: number?): FakeInstance?
	local Child = Instances.FindFirstChild(self, Name)
	if Child == nil and Timeout == nil then
		error(`FakeGame: nothing called {Name} is in {self.Name}; require the server module first`, 2)
	end
	return Child
end

function Instances.GetChildren(self: FakeInstance): { FakeInstance }
	local Children = {}
	for _, Child in self.World.Instances do
		if Child.Parent == self then
			table.insert(Children, Child)
		end
	end
	return Children
end

function Instances.IsA(self: FakeInstance, ClassName: string): boolean
	return self.ClassName == ClassName or ClassName == "Instance"
end

function Instances.GetAttribute(self: FakeInstance, Name: string): any
	return self.Attributes[Name]
end

function Instances.SetAttribute(self: FakeInstance, Name: string, Value: any)
	self.Attributes[Name] = Value
end

function Instances.Destroy(self: FakeInstance)
	self.Parent = nil
end

function Instances.GetService(self: FakeInstance, Name: string): FakeInstance
	if Name == "RunService" then
		return self.RunService
	end
	local Service = self.World.Shared[Name]
	if Service == nil then
		error(`FakeGame: a library asked for {Name}, which has no stand-in; add it to FakeGame`, 2)
	end
	return Service
end

function Instances.IsServer(self: FakeInstance): boolean
	return self.Side == "Server"
end

function Instances.IsClient(self: FakeInstance): boolean
	return self.Side == "Client"
end

function Instances.IsRunning(_: FakeInstance): boolean
	return true
end

function Instances.IsStudio(_: FakeInstance): boolean
	return true
end

function Instances.GetPlayers(self: FakeInstance): { FakeInstance }
	return { self.World.Player }
end

function Instances.FireServer(self: FakeInstance, ...: any)
	self.World.LastFrame = { Remote = self, Arguments = table.pack(...) }
end

function Instances.FireClient(_: FakeInstance, _: FakeInstance, ...: any) end

function Instances.FireAllClients(_: FakeInstance, ...: any) end

function FakeGame.New(): World
	local World: World = {
		Instances = {},
		Shared = {},
		Games = {},
		Player = nil :: any,
		LastFrame = nil,
	}
	local Players = NewInstance(World, "Players")
	Players.MaxPlayers = 1
	World.Shared.Players = Players
	World.Shared.ReplicatedStorage = NewInstance(World, "ReplicatedStorage")

	local Player = NewInstance(World, "Player")
	Player.Name = "BenchPlayer"
	Player.UserId = 1
	Player.Parent = Players
	Players.LocalPlayer = Player
	World.Player = Player

	for _, Side in SIDES do
		local Game = NewInstance(World, "DataModel", Side)
		Game.RunService = NewInstance(World, "RunService", Side)
		World.Games[Side] = Game
	end
	return World
end

function FakeGame.Load(World: World, Side: Side, Module: ModuleScript): any
	Entered = { World = World, Side = Side }
	local Ok, Loaded = pcall(require, Module)
	Entered = nil
	if not Ok then
		error(Loaded, 0)
	end
	return Loaded
end

function FakeGame.Current(): (FakeInstance, { new: (ClassName: string) -> FakeInstance }, { [string]: any })
	if Entered == nil then
		error("FakeGame: a copy from vendor/serialize was required outside FakeGame.Load, so it has no world to run in", 2)
	end
	local World = Entered.World
	local InstanceLibrary = {
		new = function(ClassName: string): FakeInstance
			return NewInstance(World, ClassName)
		end,
	}
	return World.Games[Entered.Side], InstanceLibrary, {}
end

function FakeGame.Flush(World: World)
	for _, Step in World.Games.Client.RunService.Heartbeat.Handlers do
		Step(1 / 60)
	end
end

function FakeGame.Receive(World: World)
	local Frame = World.LastFrame
	if Frame == nil then
		return
	end
	local Arguments = Frame.Arguments
	for _, Handler in Frame.Remote.OnServerEvent.Handlers do
		Handler(World.Player, table.unpack(Arguments, 1, Arguments.n))
	end
end

function FakeGame.FrameBytes(World: World): number
	local Frame = World.LastFrame
	if Frame == nil then
		return 0
	end
	local Bytes = 0
	for Index = 1, Frame.Arguments.n do
		local Argument = Frame.Arguments[Index]
		if type(Argument) == "buffer" then
			Bytes += buffer.len(Argument)
		elseif type(Argument) == "string" then
			Bytes += #Argument
		end
	end
	return Bytes
end

return FakeGame
