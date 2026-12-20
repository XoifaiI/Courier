--!strict
--!optimize 2

--[=[
	Event: the record the runtime keeps for an event, which runs the event's middleware and its
	handler, and the Call a middleware receives

	A middleware is a function of the event's Call; it can change Call.Args, which the handler
	then receives, or Reject the call, which stops the middleware after it and the handler. A
	message's middleware and handler run on a thread of their own, as an invoke's do, so a
	middleware that errors or yields never stops the frame it came in. A function's handler is
	called under pcall: its failure is warned about and the caller is told "the handler failed",
	and a rejected call is told the reason the middleware gave. Reply, which the generated code
	sets on a function's record, carries that answer back

	A schema module types each event's Call exactly; Middleware takes (Call: never) so the
	runtime accepts any of them, and AddMiddleware casts it back

	Return type: the Event class, made with Event.New
	Example usage:
		local Record = Event.New("Hello", Pack, Unpack)
		local Remove = Record:AddMiddleware(function(Call)
			Call:Reject("not now")
		end)
--]=]

local Runner = require("./Runner")

local Spawn = Runner.Spawn

local REJECTED = "the call was rejected"
local NOTHING_HANDLES = "nothing handles this call"
local HANDLER_FAILED = "the handler failed"

export type Args = { [string]: unknown }

export type Reply = (Peer: Player?, CallId: number, Success: boolean, ...any) -> ()

export type Middleware = (Call: never) -> ()

type Handler = Runner.Handler

type CallData = {
	read Name: string,
	read Player: Player?,
	Args: Args,
	read Shared: { [unknown]: unknown },
	Rejection: string?,
}

type CallImpl = {
	__index: CallImpl,
	Reject: (self: CallData, Reason: string) -> (),
}

export type Call = setmetatable<CallData, CallImpl>

type EventData = {
	read Name: string,
	read Pack: (...any) -> Args,
	read Unpack: (Args: Args) -> ...any,
	Middlewares: { (Call: Call) -> () },
	Reply: Reply?,
}

type EventClass = {
	__index: EventClass,
	New: (Name: string, Pack: (...any) -> Args, Unpack: (Args: Args) -> ...any) -> Event,
	AddMiddleware: (self: EventData, Middleware: Middleware) -> () -> (),
	RunMiddlewares: (self: EventData, Sender: Player?, Args: Args) -> Call,
	HandleMessage: (self: EventData, Handler: Handler, Sender: Player?, ...any) -> (),
	HandleMessageThroughMiddlewares: (self: EventData, Handler: Handler, Sender: Player?, ...any) -> (),
	HandleInvoke: (self: EventData, Handler: unknown, Sender: Player?, CallId: number, ...any) -> (),
	AnswerInvoke: (
		self: EventData,
		Reply: Reply,
		Handler: (...any) -> ...any,
		Sender: Player?,
		CallId: number,
		...any
	) -> (),
}

export type Event = setmetatable<EventData, EventClass>

local CallProto = {} :: CallImpl
CallProto.__index = CallProto

local Event = {} :: EventClass
Event.__index = Event

local function SendResults(Reply: Reply, Name: string, Sender: Player?, CallId: number, Success: boolean, ...: any)
	if Success then
		Reply(Sender, CallId, true, ...)
		return
	end
	warn(`Courier: the handler for {Name} failed: {(...)}`)
	Reply(Sender, CallId, false, HANDLER_FAILED)
end

function CallProto.Reject(self: CallData, Reason: string): ()
	self.Rejection = Reason or REJECTED
end

function Event.New(Name: string, Pack: (...any) -> Args, Unpack: (Args: Args) -> ...any): Event
	return setmetatable({
		Name = Name,
		Pack = Pack,
		Unpack = Unpack,
		Middlewares = {},
	}, Event) :: Event
end

function Event.AddMiddleware(self: EventData, Middleware: Middleware): () -> ()
	local Added = Middleware :: (Call: Call) -> ()
	if not table.find(self.Middlewares, Added) then
		local Middlewares = table.clone(self.Middlewares)
		table.insert(Middlewares, Added)
		self.Middlewares = Middlewares
	end
	return function()
		local Index = table.find(self.Middlewares, Added)
		if Index then
			local Middlewares = table.clone(self.Middlewares)
			table.remove(Middlewares, Index)
			self.Middlewares = Middlewares
		end
	end
end

function Event.RunMiddlewares(self: EventData, Sender: Player?, Args: Args): Call
	local Call: Call = setmetatable({
		Name = self.Name,
		Player = Sender,
		Args = Args,
		Shared = {},
	}, CallProto) :: Call
	for _, Middleware in self.Middlewares do
		Middleware(Call)
		if Call.Rejection then
			break
		end
	end
	return Call
end

function Event.HandleMessage(self: EventData, Handler: Handler, Sender: Player?, ...: any): ()
	if self.Middlewares[1] == nil then
		if Sender then
			Spawn(Handler, Sender, ...)
		else
			Spawn(Handler, ...)
		end
		return
	end
	Spawn(Event.HandleMessageThroughMiddlewares, self, Handler, Sender, ...)
end

function Event.HandleMessageThroughMiddlewares(self: EventData, Handler: Handler, Sender: Player?, ...: any): ()
	local Call = Event.RunMiddlewares(self, Sender, self.Pack(...))
	if Call.Rejection then
		return
	end
	if Sender then
		Handler(Sender, self.Unpack(Call.Args))
	else
		Handler(self.Unpack(Call.Args))
	end
end

function Event.HandleInvoke(self: EventData, Handler: unknown, Sender: Player?, CallId: number, ...: any): ()
	local Reply = self.Reply
	if Reply == nil then
		error("Courier: a function's event has no Reply to answer its calls with")
	end
	if type(Handler) ~= "function" then
		Reply(Sender, CallId, false, NOTHING_HANDLES)
		return
	end
	Spawn(Event.AnswerInvoke, self, Reply, Handler :: (...any) -> ...any, Sender, CallId, ...)
end

function Event.AnswerInvoke(
	self: EventData,
	Reply: Reply,
	Handler: (...any) -> ...any,
	Sender: Player?,
	CallId: number,
	...: any
): ()
	if self.Middlewares[1] == nil then
		if Sender then
			SendResults(Reply, self.Name, Sender, CallId, pcall(Handler, Sender, ...))
		else
			SendResults(Reply, self.Name, Sender, CallId, pcall(Handler, ...))
		end
		return
	end

	local Call = Event.RunMiddlewares(self, Sender, self.Pack(...))
	local Rejection = Call.Rejection
	if Rejection then
		Reply(Sender, CallId, false, Rejection)
		return
	end
	if Sender then
		SendResults(Reply, self.Name, Sender, CallId, pcall(Handler, Sender, self.Unpack(Call.Args)))
	else
		SendResults(Reply, self.Name, Sender, CallId, pcall(Handler, self.Unpack(Call.Args)))
	end
end

return table.freeze(Event)
