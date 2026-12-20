--!strict
--!native
--!optimize 2

--[=[
	Runner: the reused thread Courier runs handlers on, and Deliver, which hands a received
	message to its handler. Given the event's record, Deliver calls the record's HandleMessage,
	which runs the event's middleware first

	A handler runs on an idle thread. One that yields keeps its thread; one that returns hands it
	back, and a handler run from inside another hands back a second, which waits among the
	spares, at most MAX_SPARE_THREADS of them. A handler's error is raised from a new thread, so
	Roblox reports it and the code that ran the handler carries on

	Deliver resumes the idle thread itself rather than calling Spawn, and Deliver1 to Deliver3 are
	Deliver for messages of one to three values, which take them as named parameters rather than
	varargs: both measured faster than the general path. The four are written out because each
	arity must pass its values straight on

	Return type: Spawn, Deliver, Deliver1, Deliver2 and Deliver3
	Example usage:
		local Thread = Runner.Spawn(function(Name)
			print(Name)
		end, "Courier")
--]=]

export type Handler = (...any) -> ()

export type Record = {
	HandleMessage: (self: any, Handler: Handler, Sender: Player?, ...any) -> (),
}

local MAX_SPARE_THREADS = 16

local IdleThread: thread? = nil
local SpareThreads: { thread } = {}

local RaiseOnThread: (Message: string, Level: number) -> never = error

local function RunHandler(Handler: Handler, ...: any)
	local Acquired = IdleThread
	IdleThread = nil
	Handler(...)
	local Returned = IdleThread
	IdleThread = Acquired
	if Returned and #SpareThreads < MAX_SPARE_THREADS then
		table.insert(SpareThreads, Returned)
	end
end

local function RunHandlers()
	while true do
		RunHandler(coroutine.yield())
	end
end

local function TakeSpareThread(): thread
	local Spare = table.remove(SpareThreads)
	if Spare then
		return Spare
	end
	local Created = coroutine.create(RunHandlers)
	coroutine.resume(Created)
	return Created
end

local function TakeIdleThread(): thread
	local Thread = IdleThread
	if Thread then
		return Thread
	end
	local Taken = TakeSpareThread()
	IdleThread = Taken
	return Taken
end

local function Raise(Thread: thread, Problem: string?)
	task.spawn(RaiseOnThread, debug.traceback(Thread, Problem), 0)
end

local function Spawn(Handler: Handler, ...: any): thread
	local Thread = TakeIdleThread()
	local Resumed, Problem = coroutine.resume(Thread, Handler, ...)
	if not Resumed then
		Raise(Thread, Problem)
	end
	return Thread
end

local function Deliver(Record: Record?, Handler: Handler, Sender: Player?, ...: any): ()
	if Record then
		Record:HandleMessage(Handler, Sender, ...)
		return
	end
	local Thread = TakeIdleThread()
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

local function Deliver1(Record: Record?, Handler: Handler, Sender: Player?, A: any): ()
	if Record then
		Record:HandleMessage(Handler, Sender, A)
		return
	end
	local Thread = TakeIdleThread()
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

local function Deliver2(Record: Record?, Handler: Handler, Sender: Player?, A: any, B: any): ()
	if Record then
		Record:HandleMessage(Handler, Sender, A, B)
		return
	end
	local Thread = TakeIdleThread()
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

local function Deliver3(Record: Record?, Handler: Handler, Sender: Player?, A: any, B: any, C: any): ()
	if Record then
		Record:HandleMessage(Handler, Sender, A, B, C)
		return
	end
	local Thread = TakeIdleThread()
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

return table.freeze({
	Spawn = Spawn,
	Deliver = Deliver,
	Deliver1 = Deliver1,
	Deliver2 = Deliver2,
	Deliver3 = Deliver3,
})
