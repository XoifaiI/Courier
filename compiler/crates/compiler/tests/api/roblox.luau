--!nocheck
-- A stand-in for the parts of Roblox the Courier runtime uses, so a server and a client runtime
-- can run in one luau.exe process: services, instances, remotes, task and warn. api.rs puts
-- `local game, script, Instance, task, warn = require(...).Globals()` atop each runtime file.
--
-- Whichever side is current (SetSide) is the one a runtime asks about when it is required and
-- binds. Remotes queue what is fired; Step runs Heartbeat on the server, then the client, then
-- delivers what was queued, as one frame of the engine would. Advance moves the clock for
-- task.delay. Errors raised in spawned threads and warnings are kept for the harness to read.

local Roblox = {}

local Side = "Server"
local Now = 0
local Queue = {}
local Timers = {}
Roblox.Errors = {}
Roblox.Warnings = {}

function Roblox.SetSide(Which: string)
	Side = Which
end

-- Signals

local function NewSignal()
	local Signal = { Handlers = {} }
	function Signal:Connect(Handler)
		table.insert(self.Handlers, Handler)
		return {
			Disconnect = function()
				local Index = table.find(self.Handlers, Handler)
				if Index then
					table.remove(self.Handlers, Index)
				end
			end,
		}
	end
	function Signal:Fire(...)
		for _, Handler in table.clone(self.Handlers) do
			Handler(...)
		end
	end
	return Signal
end

-- Instances

local Methods = {}

function Methods:WaitForChild(Name: string)
	for _, Child in self.Children do
		if Child.Name == Name then
			return Child
		end
	end
	error(`{self.Name} has no child {Name}, and a test cannot wait for one`)
end

function Methods:SetAttribute(Name: string, Value: any)
	self.Attributes[Name] = Value
end

function Methods:GetAttribute(Name: string): any
	return self.Attributes[Name]
end

function Methods:FireClient(Player, ...)
	assert(Side == "Server", "only the server fires a client")
	table.insert(Queue, { To = "Client", Remote = self, Arguments = table.pack(...) })
end

function Methods:FireServer(...)
	assert(Side == "Client", "only a client fires the server")
	table.insert(Queue, { To = "Server", Remote = self, Arguments = table.pack(Roblox.LocalPlayer, ...) })
end

local InstanceMeta = {}

function InstanceMeta.__index(Object, Key)
	if Key == "Parent" then
		return rawget(Object, "ParentObject")
	end
	return Methods[Key]
end

function InstanceMeta.__newindex(Object, Key, Value)
	if Key == "Parent" then
		rawset(Object, "ParentObject", Value)
		table.insert(Value.Children, Object)
		return
	end
	rawset(Object, Key, Value)
end

local function NewObject(ClassName: string, Name: string)
	local Object = { ClassName = ClassName, Name = Name, Children = {}, Attributes = {} }
	if ClassName == "RemoteEvent" or ClassName == "UnreliableRemoteEvent" then
		Object.OnServerEvent = NewSignal()
		Object.OnClientEvent = NewSignal()
	end
	return setmetatable(Object, InstanceMeta)
end

local Instance = {
	new = function(ClassName: string)
		return NewObject(ClassName, ClassName)
	end,
}

-- Services

Roblox.LocalPlayer = { Name = "Player1", UserId = 1 }

local Players = {
	PlayerAdded = NewSignal(),
	PlayerRemoving = NewSignal(),
	LocalPlayer = Roblox.LocalPlayer,
}
function Players:GetPlayers()
	return { Roblox.LocalPlayer }
end

local Heartbeats = { Server = NewSignal(), Client = NewSignal() }
local RunService = {}
function RunService:IsServer(): boolean
	return Side == "Server"
end
RunService.Heartbeat = {
	Connect = function(_, Handler)
		return Heartbeats[Side]:Connect(Handler)
	end,
}

local Services = { Players = Players, RunService = RunService }
local game = {}
function game:GetService(Name: string)
	return Services[Name] or error(`the stand-in has no {Name}`)
end

-- The runtime's own script, which holds the remotes for both sides.
local script = NewObject("ModuleScript", "Courier")

-- task

local function Run(Thread: thread, ...)
	local Resumed, Problem = coroutine.resume(Thread, ...)
	if not Resumed then
		table.insert(Roblox.Errors, tostring(Problem))
	end
end

local task = {}

function task.spawn(Work, ...)
	local Thread = if type(Work) == "thread" then Work else coroutine.create(Work)
	Run(Thread, ...)
	return Thread
end

function task.delay(Seconds: number, Work, ...)
	local Thread = coroutine.create(Work)
	table.insert(Timers, { At = Now + Seconds, Thread = Thread, Arguments = table.pack(...) })
	return Thread
end

function task.cancel(Thread: thread)
	for Index, Timer in Timers do
		if Timer.Thread == Thread then
			table.remove(Timers, Index)
			break
		end
	end
	coroutine.close(Thread)
end

local function warn(...)
	local Parts = table.pack(...)
	for Index = 1, Parts.n do
		Parts[Index] = tostring(Parts[Index])
	end
	table.insert(Roblox.Warnings, table.concat(Parts, " ", 1, Parts.n))
end

function Roblox.Globals()
	return game, script, Instance, task, warn
end

-- The engine's frame

-- Runs Heartbeat on both sides, then delivers what they fired, in the order it was fired.
function Roblox.Step()
	local Was = Side
	Side = "Server"
	Heartbeats.Server:Fire(1 / 60)
	Side = "Client"
	Heartbeats.Client:Fire(1 / 60)
	local Delivering = Queue
	Queue = {}
	for _, Message in Delivering do
		Side = Message.To
		local Signal = if Message.To == "Server" then Message.Remote.OnServerEvent else Message.Remote.OnClientEvent
		Signal:Fire(table.unpack(Message.Arguments, 1, Message.Arguments.n))
	end
	Side = Was
end

-- Moves the clock and runs the timers it passes.
function Roblox.Advance(Seconds: number)
	Now += Seconds
	local Due = {}
	for Index = #Timers, 1, -1 do
		if Timers[Index].At <= Now then
			table.insert(Due, 1, table.remove(Timers, Index))
		end
	end
	for _, Timer in Due do
		Run(Timer.Thread, table.unpack(Timer.Arguments, 1, Timer.Arguments.n))
	end
end

return Roblox
