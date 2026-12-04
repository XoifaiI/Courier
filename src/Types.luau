--!strict

--[=[
	Types: the shapes the runtime and generated schema modules share

	A schema module types each event's Call exactly; Middleware takes (Call: never) so the runtime
	accepts any of them. A Schema is one side's module, so it has the readers of that side only: the
	server's reads frames OnServer and a client's OnClient. It has Forget only on the server, where a
	client sends a delta event; it drops what a player that left last sent of those events. It has
	SetOnFull only where it writes messages, as a side that sends nothing never fills a stream

	Return type: nothing; require it for its exported types
--]=]

export type Packed = { n: number, [number]: any }

type FutureImpl<T...> = {
	__index: FutureImpl<T...>,

	Wait: (self: Future<T...>, Timeout: number?) -> T...,
	Cancel: (self: Future<T...>) -> (),

	Data: (self: Future<T...>) -> T...,
	Happened: (self: Future<T...>) -> boolean,
	Cancelled: (self: Future<T...>) -> (boolean, any),
}

export type Future<T...> = setmetatable<{}, FutureImpl<T...>>

export type Result<T, E> =
	{
		read Result: "Success",
		read Value: T,
	}
	| {
		read Result: "Error",
		read Reason: E,
	}

export type Args = { [string]: unknown }

export type Call = {
	read Name: string,
	read Player: Player?,
	Args: Args,
	read Shared: { [unknown]: unknown },
	State: Result<nil, string>,
	read Reject: (self: Call, Reason: string) -> (),
}

export type Middleware = (Call: never) -> ()

export type Reply = (Peer: Player?, CallId: number, Success: boolean, ...any) -> ()

type EventImpl = {
	__index: EventImpl,
	AddMiddleware: (self: Event, Middleware: Middleware) -> () -> (),
	RunMiddlewares: (self: Event, Sender: Player?, Args: Args) -> (Call?, string?),
	Handle: (self: Event, Handler: (...any) -> (), Sender: Player?, ...any) -> (),
	HandleThroughMiddlewares: (self: Event, Handler: (...any) -> (), Sender: Player?, ...any) -> (),
	Respond: (self: Event, Handler: (...any) -> ...any, Sender: Player?, CallId: number, ...any) -> (),
	HandleInvoke: (self: Event, Handler: any, Sender: Player?, CallId: number, ...any) -> (),
}

export type Event = setmetatable<{
	read Name: string,
	read Pack: (...any) -> Args,
	read Unpack: (Args: Args) -> ...any,
	Middlewares: { (Call: Call) -> () },
	Reply: Reply?,
}, EventImpl>

export type Stream = buffer

export type Schema = {
	NewStream: (Capacity: number) -> Stream,
	SetOnFull: ((Handler: (Stream: Stream) -> ()) -> ())?,
	IsEmpty: (Stream: Stream) -> boolean,
	Finish: (Stream: Stream) -> (buffer, { any }?),
	ReadReliableOnServer: ((Frame: buffer, Sender: Player, Received: { any }?) -> boolean)?,
	ReadUnreliableOnServer: ((Frame: buffer, Sender: Player, Received: { any }?) -> boolean)?,
	ReadReliableOnClient: ((Frame: buffer, Received: { any }?) -> boolean)?,
	ReadUnreliableOnClient: ((Frame: buffer, Received: { any }?) -> boolean)?,
	Forget: ((Player: Player) -> ())?,
	SchemaHash: number,
}

export type Config = {
	ReliableCapacity: number,
	UnreliableCapacity: number,
	InvokeTimeout: number,
	MaxFrameBytes: number,
	OnFrame: ((Player: Player, Success: boolean) -> ())?,
}

return nil
