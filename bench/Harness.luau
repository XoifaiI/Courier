--!strict

--[=[
	Harness: what every run shares. The libraries and events Config picks, Size, an estimate of the
	bytes a value costs to send (8 for a number, 12 for a Vector3, 1 for a boolean, 4 for anything
	else, the length of a string or buffer, a table as its keys and values), the memory each
	library's modules hold, Markdown tables for the results, and the remotes the Benchmark and
	Attack runs use to coordinate the client that sends with the server that measures.

	Requiring it on the server makes the two coordination remotes and PART_COUNT parts in a
	persistent model in Workspace, which Tests' Instance fields name; the client waits for them,
	and both sides hand Tests the parts in the same order.
	Results are printed on the server, so Print from the client goes through Call. Drain waits
	DRAIN_FRAMES Heartbeats on the client, then a round trip to the server, so what a library
	buffered for that many frames has arrived before the next step; a library that buffers longer
	shows as lost. Call, Notify and Drain work on the client only.

	No run starts from here: Config.Run names the run and Server.server.luau and Client.client.luau
	start it.

	Return type: the Harness module
	Example usage:
		for _, Event in Harness.Events() do
			local Pool = Tests.Pool(Event)
		end
		Harness.Print("Benchmark results", Rows.Text())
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
local PART_COUNT = 64
local PARTS_NAME = "BenchParts"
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

local function MakeParts(): Model
	local Holder = Instance.new("Model")
	Holder.Name = PARTS_NAME
	Holder.ModelStreamingMode = Enum.ModelStreamingMode.Persistent
	for Index = 1, PART_COUNT do
		local Part = Instance.new("Part")
		Part.Name = tostring(Index)
		Part.Anchored = true
		Part.CanCollide = false
		Part.CanQuery = false
		Part.Transparency = 1
		Part.Size = Vector3.one
		Part.Position = Vector3.new(Index * 2, -20, 0)
		Part.Parent = Holder
	end
	Holder.Parent = workspace
	return Holder
end

local function WaitForParts(): Instance
	local Holder = workspace:WaitForChild(PARTS_NAME)
	while #Holder:GetChildren() < PART_COUNT do
		Holder.ChildAdded:Wait()
	end
	return Holder
end

local function PartsOf(Holder: Instance): { BasePart }
	local Parts: { BasePart } = {}
	for Index = 1, PART_COUNT do
		Parts[Index] = Holder:FindFirstChild(tostring(Index)) :: BasePart
	end
	return Parts
end

Tests.UseParts(PartsOf(if IS_SERVER then MakeParts() else WaitForParts()))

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

function Harness.Events(): { Tests.Event }
	local Names = Config.Events
	if Names == nil then
		return table.clone(Tests.Events)
	end
	local Out: { Tests.Event } = {}
	for _, Name in Names do
		table.insert(Out, assert(Tests.ByName[Name], `Bench: there is no event called {Name}`))
	end
	return Out
end

function Harness.Roots(): { Instance }
	return { ReplicatedStorage, workspace }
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
