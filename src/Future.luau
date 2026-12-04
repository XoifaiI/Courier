--!strict
--!optimize 2

--[=[
	Future: a call whose results you can wait on, and the reused thread Courier runs handlers on.
	Deliver hands a received message to its handler. Given the event's record, it calls the
	record's Handle, which runs the event's middleware first

	Wait gives the results. After a failure or a Pending timeout it gives one nil, and after a
	cancel or a timeout of Wait itself it gives nothing. Happened is true when the call finished
	without an error. Cancelled is true for a cancelled or failed Future, and gives the error if
	there was one. A Future whose callback returns another Future ends when that one does, the
	same way, unless it is cancelled first. Pending gives a Future and the Done that ends it; its
	OnCancel runs if it is cancelled or times out before Done

	Handlers run on an idle thread. One that yields keeps its thread; one that returns hands it
	back, and a handler run from inside another hands back a second, which waits among the
	spares, at most MAX_SPARE_THREADS of them. A handler's error is raised from a new thread, so
	Roblox reports it and the code that ran the handler carries on. Deliver resumes the idle thread
	itself rather than calling Spawn. Measured: 73 ns a message against 85 ns through Spawn.
	Deliver1 to Deliver3 are Deliver for messages of one to three values, which take them as named
	parameters rather than varargs. Measured: 13 ns a message less natively and 16 interpreted

	Return type: New, Pending, Spawn, Deliver to Deliver3, IsFuture, FromWeakFuture, and Completed,
	Cancelled and Errored for Futures that have already ended
	Example usage:
		local Done = Future.New(function()
			return 1
		end)
		print(Done:Wait(5))
--]=]

local Types = require("./Types")

type Event = Types.Event
type Future<T...> = Types.Future<T...>
type Packed = Types.Packed

local Pack = table.pack :: (...any) -> Packed

local HASNT_HAPPENED = "Future hasn't happened yet"
local ALREADY_HAPPENED = "Future already happened or was cancelled"
local TIMED_OUT = "Future timed out"

local Future = {}
Future.__index = Future

type Private<T...> = {
	Result: Packed?,
	WasCancelled: boolean,

	Waiting: { thread },
	Timeouts: { thread },

	Thread: thread?,
	OnCancel: (() -> ())?,
}

type FutureReference<T...> = setmetatable<{ Inst: Future<T...> }, { __mode: "v" }>
type TimeoutReference<T...> = setmetatable<{ Inst: Future<T...>, Caller: thread }, { __mode: "v" }>

local MAX_SPARE_THREADS = 16

local FreeThread: thread? = nil
local SpareThreads: { thread } = {}

local function RunHandler(Handler: (...any) -> (), ...: any)
	local Acquired = FreeThread
	FreeThread = nil
	Handler(...)
	local Returned = FreeThread
	FreeThread = Acquired
	if Returned and #SpareThreads < MAX_SPARE_THREADS then
		table.insert(SpareThreads, Returned)
	end
end

local function Runner()
	while true do
		RunHandler(coroutine.yield())
	end
end

local function NewRunner(): thread
	local Spare = table.remove(SpareThreads)
	if Spare then
		return Spare
	end
	local Created = coroutine.create(Runner)
	coroutine.resume(Created)
	return Created
end

local function FreeRunner(): thread
	local Thread = FreeThread
	if Thread then
		return Thread
	end
	local Created = NewRunner()
	FreeThread = Created
	return Created
end

local RaiseOnThread: (Message: string, Level: number) -> never = error

local function Raise(Thread: thread, Problem: string?)
	task.spawn(RaiseOnThread, debug.traceback(Thread, Problem), 0)
end

local function Spawn(Handler: (...any) -> (), ...: any): thread
	local Thread = FreeRunner()
	local Resumed, Problem = coroutine.resume(Thread, Handler, ...)
	if not Resumed then
		Raise(Thread, Problem)
	end
	return Thread
end

local function Deliver(Record: Event?, Handler: (...any) -> (), Sender: Player?, ...: any)
	if Record then
		Record:Handle(Handler, Sender, ...)
		return
	end
	local Thread = FreeRunner()
	local Resumed, Problem
	if Sender then
		Resumed, Problem = coroutine.resume(Thread, Handler, Sender, ...)
	else
		Resumed, Problem = coroutine.resume(Thread, Handler, ...)
	end
	if not Resumed then
		Raise(Thread, Problem)
	end
end

local function Deliver1(Record: Event?, Handler: (...any) -> (), Sender: Player?, A: any)
	if Record then
		Record:Handle(Handler, Sender, A)
		return
	end
	local Thread = FreeRunner()
	local Resumed, Problem
	if Sender then
		Resumed, Problem = coroutine.resume(Thread, Handler, Sender, A)
	else
		Resumed, Problem = coroutine.resume(Thread, Handler, A)
	end
	if not Resumed then
		Raise(Thread, Problem)
	end
end

local function Deliver2(Record: Event?, Handler: (...any) -> (), Sender: Player?, A: any, B: any)
	if Record then
		Record:Handle(Handler, Sender, A, B)
		return
	end
	local Thread = FreeRunner()
	local Resumed, Problem
	if Sender then
		Resumed, Problem = coroutine.resume(Thread, Handler, Sender, A, B)
	else
		Resumed, Problem = coroutine.resume(Thread, Handler, A, B)
	end
	if not Resumed then
		Raise(Thread, Problem)
	end
end

local function Deliver3(Record: Event?, Handler: (...any) -> (), Sender: Player?, A: any, B: any, C: any)
	if Record then
		Record:Handle(Handler, Sender, A, B, C)
		return
	end
	local Thread = FreeRunner()
	local Resumed, Problem
	if Sender then
		Resumed, Problem = coroutine.resume(Thread, Handler, Sender, A, B, C)
	else
		Resumed, Problem = coroutine.resume(Thread, Handler, A, B, C)
	end
	if not Resumed then
		Raise(Thread, Problem)
	end
end

local function TryRemove(Table: any, Value: any): boolean
	local Position = table.find(Table, Value)
	return Position ~= nil and table.remove(Table, Position) ~= nil
end

local function ToPrivate<T...>(self: Future<T...>): Private<T...>
	return self :: Private<T...>
end

local function FromWeakFuture<T...>(Object: any): Future<T...>?
	if type(Object) == "table" and Object.__future then
		local Private = ToPrivate(Object)
		Private.Waiting = Private.Waiting or {}
		Private.Timeouts = Private.Timeouts or {}

		return setmetatable(Object, Future)
	end

	return nil
end

local function Unpack<T...>(self: Private<T...> | Future<T...>): T...
	local Data = (self :: Private<T...>).Result
	if Data and Data[1] == true then
		return table.unpack(Data, 2, Data.n)
	end
	return nil :: any
end

local function Finish<T...>(self: Private<T...>, ...)
	for _, TimeoutThread in self.Timeouts do
		if coroutine.status(TimeoutThread) ~= "suspended" then
			continue
		end

		task.cancel(TimeoutThread)
	end

	local Waiting = self.Waiting
	self.Waiting = {}
	table.clear(self.Timeouts)

	for _, WaitingThread in Waiting do
		if coroutine.status(WaitingThread) ~= "suspended" then
			continue
		end

		task.spawn(WaitingThread, ...)
	end
end

local function FutureIsHappening<T...>(self: Future<T...>): boolean
	local Private = ToPrivate(self)

	return Private.Result == nil and not Private.WasCancelled
end

local function ReturnedFuture(Result: Packed): Future<...any>?
	if Result[1] ~= true then
		return nil
	end
	return FromWeakFuture(Result[2])
end

local function Adopt<T...>(self: Private<T...>, Inner: Private<T...>)
	self.Result = Inner.Result
	self.WasCancelled = Inner.WasCancelled
	self.Thread = nil

	Finish(self, Unpack(self))
end

local function Follow<T...>(self: Private<T...>, Inner: Future<T...>)
	Inner:Wait()
	if self.Result ~= nil or self.WasCancelled then
		return
	end

	Adopt(self, ToPrivate(Inner))
end

local function Settle<T...>(self: Private<T...>, ...: any)
	if self.Result ~= nil or self.WasCancelled then
		return
	end

	local Result = Pack(...)
	local Inner = ReturnedFuture(Result)
	if Inner and FutureIsHappening(Inner) then
		self.Thread = Spawn(Follow, self, Inner)
		return
	end
	if Inner then
		Adopt(self, ToPrivate(Inner))
		return
	end

	self.Result = Result
	self.Thread = nil
	Finish(self, Unpack(self))
end

local function FutureTask<Args..., Ret...>(Callback: (Args...) -> Ret..., Reference: FutureReference<Ret...>, ...: Args...)
	local Inst = Reference.Inst
	if not Inst then
		return
	end

	local Private = ToPrivate(Inst)
	Private.Thread = coroutine.running()
	Settle(Private, pcall(Callback, ...))
end

local function TimeoutTask<T...>(Reference: TimeoutReference<T...>)
	local self = coroutine.running()

	local Inst = Reference.Inst
	if not Inst then
		return
	end

	if not FutureIsHappening(Inst) then
		return
	end

	local Caller = Reference.Caller
	if not Caller then
		return
	end

	if coroutine.status(Caller) ~= "suspended" then
		return
	end

	local Private = ToPrivate(Inst)
	if not TryRemove(Private.Waiting, Caller) then
		return
	end

	if not TryRemove(Private.Timeouts, self) then
		return
	end

	if #Private.Timeouts == 0 and #Private.Waiting == 0 then
		Inst:Cancel()
	end

	task.spawn(Caller)
end

local function NewBody<T...>(): (Private<T...>, Future<T...>)
	local Body = { __future = true, WasCancelled = false, Waiting = {}, Timeouts = {} } :: Private<T...>
	return Body, setmetatable(Body :: any, Future) :: any
end

local function New<Args..., Ret...>(Callback: (Args...) -> Ret..., ...: Args...): Future<Ret...>
	local _, NewFuture = NewBody()

	local WeakReference: FutureReference<Ret...> = setmetatable({
		Inst = NewFuture,
		Caller = nil,
	}, { __mode = "v" })
	Spawn(FutureTask, Callback, WeakReference, ...)

	return NewFuture
end

local function Pending<T...>(Timeout: number?, OnCancel: (() -> ())?): (Future<T...>, (Success: boolean, ...any) -> ())
	local Body, NewFuture = NewBody()
	Body.OnCancel = OnCancel
	local Timer: thread? = nil

	local function Done(...: any)
		if Timer and coroutine.status(Timer) == "suspended" then
			task.cancel(Timer)
		end
		Settle(Body, ...)
	end

	if Timeout then
		Timer = task.delay(Timeout, function()
			if OnCancel then
				OnCancel()
			end
			Settle(Body, false, TIMED_OUT)
		end)
		Body.Thread = Timer
	end

	return NewFuture, Done
end

function Future.Wait<T...>(self: Future<T...>, Timeout: number?): T...
	if not FutureIsHappening(self) then
		return Unpack(self)
	end

	local Private, Caller = ToPrivate(self), coroutine.running()
	table.insert(Private.Waiting, Caller)

	if Timeout then
		local WeakReference: TimeoutReference<T...> = setmetatable({
			Inst = self,
			Caller = Caller,
		}, { __mode = "v" })

		table.insert(Private.Timeouts, task.delay(Timeout, TimeoutTask, WeakReference))
	end

	return coroutine.yield()
end

function Future.Cancel<T...>(self: Future<T...>): ()
	assert(FutureIsHappening(self), ALREADY_HAPPENED)
	local Private = ToPrivate(self)
	Private.WasCancelled = true

	Finish(Private)

	local Thread = Private.Thread
	Private.Thread = nil
	if Thread and Thread ~= coroutine.running() and coroutine.status(Thread) == "suspended" then
		task.cancel(Thread)
	end

	local OnCancel = Private.OnCancel
	if OnCancel then
		OnCancel()
	end
end

function Future.Happened<T...>(self: Future<T...>): boolean
	if FutureIsHappening(self) then
		return false
	end

	local Private = ToPrivate(self)
	if Private.WasCancelled then
		return false
	end

	local Data = Private.Result
	if Data then
		local Success = Data[1]
		if type(Success) == "boolean" then
			return Success
		end
	end

	return true
end

function Future.Cancelled<T...>(self: Future<T...>): (boolean, any)
	local Private = ToPrivate(self)

	local Data = Private.Result
	if Data and Data[1] == false then
		return true, Data[2]
	end

	if Private.WasCancelled then
		return true
	end

	return false
end

function Future.Data<T...>(self: Future<T...>): T...
	assert(not FutureIsHappening(self), HASNT_HAPPENED)
	return Unpack(self)
end

local function IsFuture(Value: any): boolean
	return if Value ~= nil then getmetatable(Value) == Future else false
end

local function NewCompleted<T...>(...: T...): Future<T...>
	local Body = {
		__future = true,

		Result = Pack(true, ...),
		WasCancelled = false,
		Waiting = {},
		Timeouts = {},
	} :: Private<T...>

	return setmetatable(Body :: any, Future) :: any
end

local function NewCancelled<T...>(): Future<T...>
	local Body = {
		__future = true,

		WasCancelled = true,
		Waiting = {},
		Timeouts = {},
	} :: Private<T...>

	return setmetatable(Body :: any, Future) :: any
end

local function NewErrored<T...>(ErrorMessage: string): Future<T...>
	local Body = {
		__future = true,

		WasCancelled = true,
		Waiting = {},
		Timeouts = {},
		Result = table.pack(false, ErrorMessage),
	} :: Private<T...>

	return setmetatable(Body :: any, Future) :: any
end

table.freeze(Future)
return table.freeze({
	New = New,
	Pending = Pending,
	Spawn = Spawn,
	Deliver = Deliver,
	Deliver1 = Deliver1,
	Deliver2 = Deliver2,
	Deliver3 = Deliver3,
	IsFuture = IsFuture,
	FromWeakFuture = FromWeakFuture,

	Completed = NewCompleted,
	Cancelled = NewCancelled,
	Errored = NewErrored,
})
