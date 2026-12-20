--!strict
--!native
--!optimize 2

--[=[
	Courier: the runtime behind a compiled schema. It owns the remotes, sends each player's
	messages once per Heartbeat, and runs calls. Event holds an event's middleware and handler,
	Runner the threads handlers run on, Future what an invoke gives back, and Timeouts the timer
	that fails an invoke nobody answered within Config.InvokeTimeout

	A side's generated module binds itself when required: Server.luau through BindServer and
	Client.luau through BindClient, each refusing the other side. Its schema has the frame readers
	of that side only, and Forget only on the server, where a client sends a delta event and
	Forget drops what a player that left last sent of it. SetOnFull is there only where the module
	writes messages, as a side that sends nothing never fills a stream

	Call ids are 16 bit and count up across every peer; a new call skips an id whose call is still
	waiting for its results, and fails only when all of that peer's ids are waiting. Complete frees
	an id before it settles its call, and a cancelled or timed out call frees its own. When a
	player leaves, their streams go and each of their waiting calls fails with "the player left".
	Invoke takes the request's writer and its values rather than a closure made for each call

	StreamList holds the players' streams in an array and PlayerList holds each one's player at the
	same index, so Flush walks them by index and sends without looking a stream up. The generated
	code reads PlayerStreams, PlayerList, StreamList, ClientStreams, Invoke, Complete, Event and
	the Deliver functions directly, and Unhandled for a message whose event has no handler, which
	warns once per event. A player's streams are the reliable one at index 1 and the
	unreliable one at index 2. Send, which a full stream calls, looks the owner up in StreamOwner.
	Each remote is read with its own reader, which knows only that remote's events. A stream's
	last frame stays in StreamSpare, and Finish fills it again when the next frame is the same
	length: Roblox copies a buffer when it is fired, so a sent frame is free to reuse

	ReliableCapacity and UnreliableCapacity are read when streams are made: a player's as they
	join, a client's when the schema binds. The other Config fields are read each time they are
	used. ReliableCapacity is how much a stream holds before it sends early, and MaxFrameBytes is
	the biggest frame the server will read from a client

	The server makes the remotes when the schema binds and listens on them before parenting them,
	so a client never finds a remote nobody listens to. It marks them with the schema's hash, and a
	client built from another schema or compiler version refuses to bind rather than misread frames

	Return type: the Courier runtime
	Example usage:
		local Courier = require(ReplicatedStorage.Courier)
		Courier.Config.InvokeTimeout = 10
		Courier.Config.MaxFrameBytes = 1048576
		local Net = require(ReplicatedStorage.Net.Server)
--]=]

local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

local Event = require("@self/Event")
local Future = require("@self/Future")
local Runner = require("@self/Runner")
local Timeouts = require("@self/Timeouts")

export type Call = Event.Call
export type Event = Event.Event
export type Future<T...> = Future.Future<T...>
export type Middleware = Event.Middleware

type Reply = Event.Reply
type Remote = {
	FireClient: (self: any, Player: Player, ...any) -> (),
	FireServer: (self: any, ...any) -> (),
}
type Stream = buffer
type Done = Future.Done
type ServerReader = (Frame: buffer, Sender: Player, Received: { any }?) -> boolean
type ClientReader = (Frame: buffer, Received: { any }?) -> boolean

type CommonSchema = {
	read NewStream: (Capacity: number) -> Stream,
	read SetOnFull: ((Handler: (Stream: Stream) -> ()) -> ())?,
	read IsEmpty: (Stream: Stream) -> boolean,
	read Finish: (Stream: Stream, Spare: buffer?) -> (buffer, { any }?),
	read SchemaHash: number,
}

type ServerSchema = CommonSchema & {
	read ReadReliableOnServer: ServerReader,
	read ReadUnreliableOnServer: ServerReader,
	read Forget: ((Player: Player) -> ())?,
}

type ClientSchema = CommonSchema & {
	read ReadReliableOnClient: ClientReader,
	read ReadUnreliableOnClient: ClientReader,
}

export type Config = {
	ReliableCapacity: number,
	UnreliableCapacity: number,
	InvokeTimeout: number,
	MaxFrameBytes: number,
	OnFrame: ((Player: Player, Success: boolean) -> ())?,
}

local IS_SERVER = RunService:IsServer()

local RELIABLE_STREAM = 1
local UNRELIABLE_STREAM = 2

local CALL_IDS = 65536

local NOT_BOUND = "Courier: no schema is bound yet; require the schema's module first"

local UnboundSchema: CommonSchema = {
	NewStream = function(Capacity: number): Stream
		error(NOT_BOUND)
	end,
	IsEmpty = function(Stream: Stream): boolean
		error(NOT_BOUND)
	end,
	Finish = function(Stream: Stream, Spare: buffer?): (buffer, { any }?)
		error(NOT_BOUND)
	end,
	SchemaHash = 0,
}

local Config: Config = {
	ReliableCapacity = 1048576,
	UnreliableCapacity = 900,
	InvokeTimeout = 30,
	MaxFrameBytes = 65536,
}

local Bound: CommonSchema = UnboundSchema
local Forget: ((Player: Player) -> ())? = nil

local Reliable: RemoteEvent? = nil
local Unreliable: UnreliableRemoteEvent? = nil

local PlayerStreams: { [Player]: { Stream } } = {}
local PlayerList: { Player } = {}
local StreamList: { { Stream } } = {}
local ClientStreams: { Stream } = {}
local StreamOwner: { [Stream]: Player } = {}
local StreamReliable: { [Stream]: boolean } = {}
local StreamSpare: { [Stream]: buffer } = {}

local PendingByPlayer: { [Player]: { [number]: Done } } = {}
local ClientPending: { [number]: Done } = {}
local NextCallId = 0

local WarnedFrameSize = false
local WarnedUnhandled: { [string]: true } = {}

local function PendingFor(Peer: Player?): { [number]: Done }?
	if Peer then
		return PendingByPlayer[Peer]
	end
	return ClientPending
end

local function SendFrame(Stream: Stream, Remote: Remote, Player: Player?)
	local Frame, Instances = Bound.Finish(Stream, StreamSpare[Stream])
	if Player then
		if Instances then
			Remote:FireClient(Player, Frame, Instances)
		else
			Remote:FireClient(Player, Frame)
		end
	elseif Instances then
		Remote:FireServer(Frame, Instances)
	else
		Remote:FireServer(Frame)
	end
	StreamSpare[Stream] = Frame
end

local function Send(Stream: Stream): ()
	local Remote = if StreamReliable[Stream] then Reliable else Unreliable
	if Remote then
		SendFrame(Stream, Remote, StreamOwner[Stream])
	end
end

local function NewStreams(Owner: Player?): { Stream }
	local Streams = {
		Bound.NewStream(Config.ReliableCapacity),
		Bound.NewStream(Config.UnreliableCapacity),
	}
	StreamReliable[Streams[RELIABLE_STREAM]] = true
	StreamReliable[Streams[UNRELIABLE_STREAM]] = false
	if Owner then
		StreamOwner[Streams[RELIABLE_STREAM]] = Owner
		StreamOwner[Streams[UNRELIABLE_STREAM]] = Owner
	end
	return Streams
end

local function Flush(): ()
	local ReliableRemote, UnreliableRemote = Reliable, Unreliable
	if ReliableRemote == nil or UnreliableRemote == nil then
		return
	end
	local IsEmpty = Bound.IsEmpty
	if IS_SERVER then
		for Index = 1, #StreamList do
			local Streams = StreamList[Index]
			local Player = PlayerList[Index]
			if not IsEmpty(Streams[RELIABLE_STREAM]) then
				SendFrame(Streams[RELIABLE_STREAM], ReliableRemote, Player)
			end
			if not IsEmpty(Streams[UNRELIABLE_STREAM]) then
				SendFrame(Streams[UNRELIABLE_STREAM], UnreliableRemote, Player)
			end
		end
		return
	end
	if not IsEmpty(ClientStreams[RELIABLE_STREAM]) then
		SendFrame(ClientStreams[RELIABLE_STREAM], ReliableRemote, nil)
	end
	if not IsEmpty(ClientStreams[UNRELIABLE_STREAM]) then
		SendFrame(ClientStreams[UNRELIABLE_STREAM], UnreliableRemote, nil)
	end
end

local function Accept(Read: ServerReader, Player: Player, Frame: unknown, Instances: unknown): boolean
	if typeof(Frame) ~= "buffer" then
		return false
	end
	local Length = buffer.len(Frame)
	local Max = Config.MaxFrameBytes
	if Length > Max then
		if not WarnedFrameSize then
			WarnedFrameSize = true
			warn(
				`Courier: refused a {Length} byte frame from {Player.Name}, past Config.MaxFrameBytes of {Max}; raise it if your clients send larger frames`
			)
		end
		return false
	end
	if Instances ~= nil and type(Instances) ~= "table" then
		return false
	end
	return Read(Frame, Player, Instances :: { any }?)
end

local function Receive(Read: ServerReader, Player: Player, Frame: unknown, Instances: unknown)
	local Success = Accept(Read, Player, Frame, Instances)
	local OnFrame = Config.OnFrame
	if OnFrame then
		OnFrame(Player, Success)
	end
end

local function AddPlayer(Player: Player)
	if PlayerStreams[Player] then
		return
	end
	local Streams = NewStreams(Player)
	PlayerStreams[Player] = Streams
	table.insert(PlayerList, Player)
	table.insert(StreamList, Streams)
	PendingByPlayer[Player] = {}
end

local function RemovePlayer(Player: Player)
	if Forget then
		Forget(Player)
	end
	local Streams = PlayerStreams[Player]
	if Streams then
		for _, Stream in Streams do
			StreamOwner[Stream] = nil
			StreamReliable[Stream] = nil
			StreamSpare[Stream] = nil
		end
	end
	PlayerStreams[Player] = nil
	local Index = table.find(PlayerList, Player)
	if Index then
		local Last = #PlayerList
		PlayerList[Index] = PlayerList[Last]
		StreamList[Index] = StreamList[Last]
		PlayerList[Last] = nil
		StreamList[Last] = nil
	end

	local Pending = PendingByPlayer[Player]
	PendingByPlayer[Player] = nil
	if Pending then
		for _, Settled in Pending do
			Settled(false, "the player left")
		end
	end
end

local function Invoke(Peer: Player?, Write: (Stream: Stream, CallId: number, ...any) -> (), ...: any): Future<...any>
	local Pending = PendingFor(Peer)
	if Pending == nil then
		return Future.Errored("Courier: the player left before the call was sent")
	end
	local Stream = if Peer then PlayerStreams[Peer][RELIABLE_STREAM] else ClientStreams[RELIABLE_STREAM]

	local CallId = NextCallId
	while Pending[CallId] ~= nil do
		CallId = (CallId + 1) % CALL_IDS
		if CallId == NextCallId then
			return Future.Errored(`Courier: {CALL_IDS} calls are already waiting for results, so this one was not sent`)
		end
	end
	NextCallId = (CallId + 1) % CALL_IDS

	local Job, Settled = Future.Pending(function()
		Pending[CallId] = nil
	end)
	Pending[CallId] = Settled
	local Written, Problem = pcall(Write, Stream, CallId, ...)
	if not Written then
		Pending[CallId] = nil
		Settled(false, tostring(Problem))
		return Job
	end
	Timeouts.Watch(Config.InvokeTimeout, Pending, CallId, Settled)
	return Job
end

local function Complete(Peer: Player?, CallId: number, Success: boolean, ...: any): ()
	local Pending = PendingFor(Peer)
	if Pending == nil then
		return
	end
	local Settled = Pending[CallId]
	if Settled == nil then
		return
	end
	Pending[CallId] = nil
	Settled(Success, ...)
end

local function Unhandled(Name: string): ()
	if WarnedUnhandled[Name] then
		return
	end
	WarnedUnhandled[Name] = true
	warn(
		`Courier: dropped a message for {Name}, which has no {Name}.On handler; later ones are dropped without a warning`
	)
end

local function TakeSchema(Schema: CommonSchema)
	assert(Bound == UnboundSchema, "Courier: a schema is already bound; a game uses one schema")
	Bound = Schema
	local SetOnFull = Schema.SetOnFull
	if SetOnFull then
		SetOnFull(Send)
	end
	RunService.Heartbeat:Connect(Flush)
end

local function BindServer(Schema: ServerSchema): ()
	if not IS_SERVER then
		error("Courier: the Server module was required on a client; client scripts require the Client module", 2)
	end
	TakeSchema(Schema)

	local Remotes = Instance.new("Folder")
	Remotes.Name = "Remotes"
	local ReliableRemote = Instance.new("RemoteEvent")
	ReliableRemote.Name = "Reliable"
	ReliableRemote.Parent = Remotes
	local UnreliableRemote = Instance.new("UnreliableRemoteEvent")
	UnreliableRemote.Name = "Unreliable"
	UnreliableRemote.Parent = Remotes
	Reliable = ReliableRemote
	Unreliable = UnreliableRemote
	local ReadReliable = Schema.ReadReliableOnServer
	local ReadUnreliable = Schema.ReadUnreliableOnServer
	ReliableRemote.OnServerEvent:Connect(function(Player, Frame, Instances)
		Receive(ReadReliable, Player, Frame, Instances)
	end)
	UnreliableRemote.OnServerEvent:Connect(function(Player, Frame, Instances)
		Receive(ReadUnreliable, Player, Frame, Instances)
	end)
	Remotes:SetAttribute("SchemaHash", Schema.SchemaHash)
	Remotes.Parent = script

	Forget = Schema.Forget
	for _, Player in Players:GetPlayers() do
		AddPlayer(Player)
	end
	Players.PlayerAdded:Connect(AddPlayer)
	Players.PlayerRemoving:Connect(RemovePlayer)
end

local function BindClient(Schema: ClientSchema): ()
	if IS_SERVER then
		error("Courier: the Client module was required on the server; server scripts require the Server module", 2)
	end
	local Remotes = script:WaitForChild("Remotes")
	local ServerHash = Remotes:GetAttribute("SchemaHash")
	if ServerHash ~= Schema.SchemaHash then
		error(
			`Courier: this client's schema (hash {Schema.SchemaHash}) is not the server's (hash {ServerHash}); build both from the same schema with the same compiler`,
			2
		)
	end
	TakeSchema(Schema)
	local ReliableRemote = Remotes:WaitForChild("Reliable") :: RemoteEvent
	local UnreliableRemote = Remotes:WaitForChild("Unreliable") :: UnreliableRemoteEvent
	Reliable = ReliableRemote
	Unreliable = UnreliableRemote

	local Streams = NewStreams(nil)
	ClientStreams[RELIABLE_STREAM] = Streams[RELIABLE_STREAM]
	ClientStreams[UNRELIABLE_STREAM] = Streams[UNRELIABLE_STREAM]

	ReliableRemote.OnClientEvent:Connect(Schema.ReadReliableOnClient :: (...any) -> ())
	UnreliableRemote.OnClientEvent:Connect(Schema.ReadUnreliableOnClient :: (...any) -> ())
end

return table.freeze({
	Config = Config,
	BindServer = BindServer,
	BindClient = BindClient,
	Event = Event.New,
	Invoke = Invoke,
	Complete = Complete,
	Unhandled = Unhandled,
	Deliver = Runner.Deliver,
	Deliver1 = Runner.Deliver1,
	Deliver2 = Runner.Deliver2,
	Deliver3 = Runner.Deliver3,
	PlayerStreams = PlayerStreams,
	PlayerList = PlayerList,
	StreamList = StreamList,
	ClientStreams = ClientStreams,
})
