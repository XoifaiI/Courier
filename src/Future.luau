--!strict
--!optimize 2

--[=[
	Future: a call whose results you can wait on

	A Future is Pending until it ends as Succeeded, Failed or Cancelled, and every change of
	Status goes through Conclude. Wait gives true and the results of a Succeeded Future, and false
	for any other: a Failed one, a cancelled one, or a Wait that timed out. Data gives the same for
	an ended Future. Happened is true when the call succeeded. Cancelled is true for a cancelled or
	failed Future, and gives the reason, always a string, if it failed. A Future whose callback
	returns another Future ends when that one does, the same way, unless it is cancelled first.
	Pending gives a Future and the Done that ends it; its OnCancel runs if it is cancelled before
	Done. The public Future type holds only the methods, so a caller cannot reach Status or Values

	A Future's status is set, its thread cleared and its OnCancel run before the threads waiting
	on it are resumed, so a waiter sees an ended Future

	The callback of New runs on a Runner thread and reaches its Future through a weak reference,
	so a Future nobody holds is not kept alive by its callback. A Future copied without its
	metatable, as a value passed between VMs is, is still a Future: IsFuture is the one test for
	it, and FromCopy gives such a copy its metatable back

	Return type: New, Pending, IsFuture, FromCopy, Completed, Cancelled and Errored for Futures
	that have already ended, and TIMED_OUT, the reason a timed out Future failed with
	Example usage:
		local Done = Future.New(function()
			return 1
		end)
		local Succeeded, Value = Done:Wait(5)
--]=]

local Runner = require("./Runner")

local Spawn = Runner.Spawn

type Packed = { n: number, [number]: any }

type Status = "Pending" | "Succeeded" | "Failed" | "Cancelled"

type FutureData = {
	__future: boolean,
	Status: Status,
	Values: Packed?,
	Reason: string?,

	Waiting: { thread },
	Timeouts: { thread },

	Thread: thread?,
	OnCancel: (() -> ())?,
}

type FutureImpl = {
	__index: FutureImpl,

	Wait: (self: FutureData, Timeout: number?) -> (boolean, ...any),
	Cancel: (self: FutureData) -> (),

	Data: (self: FutureData) -> (boolean, ...any),
	Happened: (self: FutureData) -> boolean,
	Cancelled: (self: FutureData) -> (boolean, string?),
}

export type Future<T...> = {
	read Wait: (self: Future<T...>, Timeout: number?) -> (boolean, T...),
	read Cancel: (self: Future<T...>) -> (),

	read Data: (self: Future<T...>) -> (boolean, T...),
	read Happened: (self: Future<T...>) -> boolean,
	read Cancelled: (self: Future<T...>) -> (boolean, string?),
}

export type Done = (Success: boolean, ...any) -> ()

type FutureReference = setmetatable<{ read Inst: FutureData }, { __mode: "v" }>
type TimeoutReference = setmetatable<{ read Inst: FutureData, read Caller: thread }, { __mode: "v" }>

local HASNT_HAPPENED = "Future hasn't happened yet"
local ALREADY_HAPPENED = "Future already happened or was cancelled"
local TIMED_OUT = "Future timed out"

local Pack = table.pack :: (...any) -> Packed

local Future = {} :: FutureImpl
Future.__index = Future

local function TryRemove(List: { thread }, Value: thread): boolean
	local Position = table.find(List, Value)
	return Position ~= nil and table.remove(List, Position) ~= nil
end

local function Results(self: FutureData): (boolean, ...any)
	local Values = self.Values
	if self.Status ~= "Succeeded" or Values == nil then
		return false
	end
	return true, table.unpack(Values, 1, Values.n)
end

local function Conclude(self: FutureData, Status: Status, Values: Packed?, Reason: string?)
	self.Status = Status
	self.Values = Values
	self.Reason = Reason
	self.Thread = nil
end

local function Wake(self: FutureData, ...: any)
	for _, TimeoutThread in self.Timeouts do
		if coroutine.status(TimeoutThread) == "suspended" then
			task.cancel(TimeoutThread)
		end
	end
	table.clear(self.Timeouts)

	for _, WaitingThread in self.Waiting do
		if coroutine.status(WaitingThread) == "suspended" then
			task.spawn(WaitingThread, ...)
		end
	end
	table.clear(self.Waiting)
end

local function IsFuture(Value: unknown): boolean
	return type(Value) == "table" and rawget(Value :: { [string]: unknown }, "__future") == true
end

local function FromCopy(Value: unknown): FutureData?
	if not IsFuture(Value) then
		return nil
	end
	local Copy = Value :: FutureData
	if getmetatable(Copy :: any) ~= Future then
		Copy.Waiting = {}
		Copy.Timeouts = {}
		setmetatable(Copy :: any, Future)
	end
	return Copy
end

local function Adopt(self: FutureData, Inner: FutureData)
	Conclude(self, Inner.Status, Inner.Values, Inner.Reason)
	Wake(self, Results(self))
end

local function Follow(self: FutureData, Inner: FutureData)
	Future.Wait(Inner)
	if self.Status ~= "Pending" then
		return
	end
	Adopt(self, Inner)
end

local function Settle(self: FutureData, Success: boolean, ...: any)
	if self.Status ~= "Pending" then
		return
	end
	if not Success then
		Conclude(self, "Failed", nil, tostring((...)))
		Wake(self, false)
		return
	end

	local Values = Pack(...)
	local Inner = FromCopy(Values[1])
	if Inner == nil then
		Conclude(self, "Succeeded", Values)
		Wake(self, true, ...)
	elseif Inner.Status == "Pending" then
		self.Thread = Spawn(Follow, self, Inner)
	else
		Adopt(self, Inner)
	end
end

local function FutureTask<Args..., Ret...>(Callback: (Args...) -> Ret..., Reference: FutureReference, ...: Args...)
	local Inst = Reference.Inst
	if not Inst then
		return
	end

	Inst.Thread = coroutine.running()
	Settle(Inst, pcall(Callback, ...))
end

local function TimeoutTask(Reference: TimeoutReference)
	local Timer = coroutine.running()

	local Inst = Reference.Inst
	if not Inst then
		return
	end

	if Inst.Status ~= "Pending" then
		return
	end

	local Caller = Reference.Caller
	if not Caller then
		return
	end

	if coroutine.status(Caller) ~= "suspended" then
		return
	end

	if not TryRemove(Inst.Waiting, Caller) then
		return
	end

	if not TryRemove(Inst.Timeouts, Timer) then
		return
	end

	if #Inst.Timeouts == 0 and #Inst.Waiting == 0 then
		Future.Cancel(Inst)
	end

	task.spawn(Caller, false)
end

local function CreateBody(Status: Status, Values: Packed?, Reason: string?): FutureData
	local Body: FutureData = {
		__future = true,
		Status = Status,
		Values = Values,
		Reason = Reason,
		Waiting = {},
		Timeouts = {},
	}
	setmetatable(Body :: any, Future)
	return Body
end

local function Create<T...>(Status: Status, Values: Packed?, Reason: string?): Future<T...>
	return (CreateBody(Status, Values, Reason) :: unknown) :: Future<T...>
end

local function New<Args..., Ret...>(Callback: (Args...) -> Ret..., ...: Args...): Future<Ret...>
	local Body = CreateBody("Pending")
	local WeakReference: FutureReference = setmetatable({ Inst = Body }, { __mode = "v" })
	Spawn(FutureTask, Callback, WeakReference, ...)
	return (Body :: unknown) :: Future<Ret...>
end

local function Pending<T...>(OnCancel: (() -> ())?): (Future<T...>, Done)
	local Body = CreateBody("Pending")
	Body.OnCancel = OnCancel

	local function Done(Success: boolean, ...: any)
		Settle(Body, Success, ...)
	end

	return (Body :: unknown) :: Future<T...>, Done
end

local function Completed<T...>(...: T...): Future<T...>
	return Create("Succeeded", Pack(...))
end

local function Cancelled<T...>(): Future<T...>
	return Create("Cancelled")
end

local function Errored<T...>(ErrorMessage: string): Future<T...>
	return Create("Failed", nil, ErrorMessage)
end

function Future.Wait(self: FutureData, Timeout: number?): (boolean, ...any)
	if self.Status ~= "Pending" then
		return Results(self)
	end

	local Caller = coroutine.running()
	table.insert(self.Waiting, Caller)

	if Timeout then
		local WeakReference: TimeoutReference = setmetatable({ Inst = self, Caller = Caller }, { __mode = "v" })
		table.insert(self.Timeouts, task.delay(Timeout, TimeoutTask, WeakReference))
	end

	return coroutine.yield()
end

function Future.Cancel(self: FutureData): ()
	assert(self.Status == "Pending", ALREADY_HAPPENED)
	local Thread = self.Thread
	Conclude(self, "Cancelled", nil, nil)

	if Thread and Thread ~= coroutine.running() and coroutine.status(Thread) == "suspended" then
		task.cancel(Thread)
	end

	local OnCancel = self.OnCancel
	if OnCancel then
		OnCancel()
	end
	Wake(self, false)
end

function Future.Happened(self: FutureData): boolean
	return self.Status == "Succeeded"
end

function Future.Cancelled(self: FutureData): (boolean, string?)
	local Status = self.Status
	if Status == "Failed" then
		return true, self.Reason
	end
	return Status == "Cancelled", nil
end

function Future.Data(self: FutureData): (boolean, ...any)
	assert(self.Status ~= "Pending", HASNT_HAPPENED)
	return Results(self)
end

table.freeze(Future)
return table.freeze({
	New = New,
	Pending = Pending,
	IsFuture = IsFuture,
	FromCopy = FromCopy :: (Value: unknown) -> Future<...any>?,

	Completed = Completed,
	Cancelled = Cancelled,
	Errored = Errored,

	TIMED_OUT = TIMED_OUT,
})
