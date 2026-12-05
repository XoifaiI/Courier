--!strict

--[=[
	Harness: what every run shares. The libraries and tests Config picks, a deep comparison of a
	delivered payload with the one sent, Size, an estimate of the bytes a value costs to send (8 for
	a number, 12 for a Vector3, 1 for a boolean, 4 for anything else, the length of a string or
	buffer, a table as its keys and values), the memory each library's modules hold, Markdown
	tables for the results, and the remotes the Throughput and Attack runs use to coordinate the
	client that sends with the server that measures.

	Requiring it on the server makes the two coordination remotes; the client waits for them.
	Results are printed on the server, so Print from the client goes through Call. Drain waits
	DRAIN_FRAMES Heartbeats on the client, then a round trip to the server, so what a library
	buffered for that many frames has arrived before the next step; a library that buffers longer
	shows as lost. Call, Notify and Drain work on the client only.

	No run starts from here: Config.Run names the run and Server.server.luau and Client.client.luau
	start it.

	Return type: the Harness module
	Example usage:
		for _, Test in Harness.Tests() do
			local Pool = Tests.Pools[Test]
		end
		Harness.Print("Serialize results", Rows.Text())
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")
local SceneAnalysisService = game:GetService("SceneAnalysisService")

local Config = require("./Config")
local Libraries = require("./Libraries")
local Tests = require("./Tests")

export type Table = {
	Row: (...string) -> (),
	Text: () -> string,
}

local DRAIN_FRAMES = 2
local MOST_SIZE_DEPTH = 64

local IS_SERVER = RunService:IsServer()
local ROOT = assert(script.Parent, "Bench: Harness has no parent")

local Calls: RemoteFunction
local Notices: RemoteEvent
if IS_SERVER then
	Calls = Instance.new("RemoteFunction")
	Calls.Name = "Calls"
	Calls.Parent = ROOT
	Notices = Instance.new("RemoteEvent")
	Notices.Name = "Notices"
	Notices.Parent = ROOT
else
	Calls = ROOT:WaitForChild("Calls") :: RemoteFunction
	Notices = ROOT:WaitForChild("Notices") :: RemoteEvent
end

local Handlers: { [string]: (Player, ...any) -> ...any } = {}
local Listeners: { [string]: (Player, ...any) -> () } = {}

local function Leaves(Node: { [string]: any }, Sizes: { [string]: number }): { [string]: number }
	local Children = Node.Children
	if Children == nil then
		Sizes[Node.Name] = Node.Size
		return Sizes
	end
	for _, Child in Children do
		Leaves(Child, Sizes)
	end
	return Sizes
end

local function Owns(Path: string, Prefix: string): boolean
	return Path == Prefix or string.sub(Path, 1, #Prefix + 1) == `{Prefix}.`
end

local Harness = {}

function Harness.Libraries(): { string }
	return table.clone(Config.Libraries or Libraries.Available())
end

function Harness.Tests(): { string }
	return table.clone(Config.Tests or Tests.Names)
end

function Harness.Roots(): { Instance }
	return { ReplicatedStorage, workspace }
end

local function SameNumber(Sent: number, Delivered: number): boolean
	return Sent == Delivered or (Sent ~= Sent and Delivered ~= Delivered)
end

function Harness.Same(Sent: any, Delivered: any): boolean
	if type(Sent) == "number" and type(Delivered) == "number" then
		return SameNumber(Sent, Delivered)
	elseif typeof(Sent) == "Vector3" and typeof(Delivered) == "Vector3" then
		return SameNumber(Sent.X, Delivered.X) and SameNumber(Sent.Y, Delivered.Y) and SameNumber(Sent.Z, Delivered.Z)
	elseif type(Sent) ~= "table" or type(Delivered) ~= "table" then
		return Sent == Delivered
	end
	for Key, Value in Sent do
		if not Harness.Same(Value, Delivered[Key]) then
			return false
		end
	end
	for Key in Delivered do
		if Sent[Key] == nil then
			return false
		end
	end
	return true
end

function Harness.Shuffled<T>(List: { T }, Seed: number): { T }
	local Out = table.clone(List)
	local Rng = Random.new(Seed)
	for Index = #Out, 2, -1 do
		local Other = Rng:NextInteger(1, Index)
		Out[Index], Out[Other] = Out[Other], Out[Index]
	end
	return Out
end

local function ModulesBytes(Scripts: { [string]: number }, Name: string): number
	local Total = 0
	for _, Prefix in Libraries.Modules(Name) do
		for Path, Bytes in Scripts do
			if Owns(Path, Prefix) then
				Total += Bytes
			end
		end
	end
	return Total
end

function Harness.MemoryOf(Name: string): number
	return ModulesBytes(Leaves(SceneAnalysisService:GetScriptMemoryAsync(), {}), Name)
end

function Harness.Memory(): { [string]: number }
	local Scripts = Leaves(SceneAnalysisService:GetScriptMemoryAsync(), {})
	local Out: { [string]: number } = {}
	for _, Name in Harness.Libraries() do
		Out[Name] = ModulesBytes(Scripts, Name)
	end
	return Out
end

local function SizeAt(Value: any, Depth: number): number
	local ValueType = typeof(Value)
	if ValueType == "buffer" then
		return buffer.len(Value)
	elseif ValueType == "string" then
		return #Value
	elseif ValueType == "table" and Depth < MOST_SIZE_DEPTH then
		local Total = 0
		for Key, Field in Value do
			Total += SizeAt(Key, Depth + 1) + SizeAt(Field, Depth + 1)
		end
		return Total
	elseif ValueType == "Vector3" then
		return 12
	elseif ValueType == "number" then
		return 8
	elseif ValueType == "boolean" then
		return 1
	end
	return 4
end

function Harness.Size(Value: any): number
	return SizeAt(Value, 0)
end

function Harness.Table(Columns: { string }): Table
	local Lines = { `|{table.concat(Columns, "|")}|`, `|{string.rep("---|", #Columns)}` }
	return {
		Row = function(...: string)
			table.insert(Lines, `|{table.concat({ ... }, "|")}|`)
		end,
		Text = function(): string
			return table.concat(Lines, "\n")
		end,
	}
end

function Harness.Handle(Name: string, Handler: (Player, ...any) -> ...any)
	Handlers[Name] = Handler
end

function Harness.Listen(Name: string, Listener: (Player, ...any) -> ())
	Listeners[Name] = Listener
end

function Harness.Call(Name: string, ...: any): ...any
	return Calls:InvokeServer(Name, ...)
end

function Harness.Notify(Name: string, ...: any)
	Notices:FireServer(Name, ...)
end

function Harness.Drain()
	for _ = 1, DRAIN_FRAMES do
		RunService.Heartbeat:Wait()
	end
	Harness.Call("Drain")
end

function Harness.Print(Title: string, Text: string)
	if IS_SERVER then
		print(`{Title}\n{Text}`)
	else
		Harness.Call("Print", Title, Text)
	end
end

if IS_SERVER then
	Handlers.Drain = function(): boolean
		return true
	end
	Handlers.Print = function(_: Player, Title: string, Text: string): boolean
		Harness.Print(Title, Text)
		return true
	end
	Calls.OnServerInvoke = function(Player: Player, Name: string, ...: any): ...any
		local Handler = Handlers[Name]
		if Handler == nil then
			error(`Bench: nothing handles "{Name}"`)
		end
		return Handler(Player, ...)
	end
	Notices.OnServerEvent:Connect(function(Player: Player, Name: string, ...: any)
		local Listener = Listeners[Name]
		if Listener then
			Listener(Player, ...)
		end
	end)
end

return Harness
