--!strict
--!optimize 2

--[=[
	Timeouts: ends the calls nobody answered in time, with one timer for many calls

	Watch puts a call in the queue for its length of wait. Every call in a queue waits as long, so
	the queue is in order of deadline, and one task.delay, armed for the oldest deadline, ends each
	call whose deadline has passed and arms itself again for the next. A call made after the wait
	changes joins the queue for the new length, so it never waits behind a later deadline

	A call is ended only if it is still waiting: when its deadline comes, the table it waits in must
	still hold its Done under its id. An answered or cancelled call has left that table, and a later
	call given the same id has a Done of its own. An ended call leaves the table before its Future
	fails, so whoever waits on it finds the id free. The queue holds each Done weakly, so an answered
	call is not kept alive until its deadline

	Each queue keeps its calls in parallel arrays from First to Last. A queue that empties starts
	again at 1, and one whose spent entries outnumber its waiting ones moves the waiting ones down
	to 1, so the arrays stay arrays while calls keep coming. The slots that move leaves behind all
	lie past the ones it fills, so it clears them without clearing a moved call

	Return type: Watch
	Example usage:
		Calls[Id] = Done
		Timeouts.Watch(30, Calls, Id, Done)
--]=]

local Future = require("./Future")

type Done = Future.Done
type Calls = { [number]: Done }

type Queue = {
	First: number,
	Last: number,
	Armed: boolean,
	Deadlines: { number },
	Calls: { Calls },
	Ids: { number },
	Dones: { Done },
}

local Queues: { [number]: Queue } = {}

local function NewQueue(): Queue
	return {
		First = 1,
		Last = 0,
		Armed = false,
		Deadlines = {},
		Calls = {},
		Ids = {},
		Dones = setmetatable({} :: { Done }, { __mode = "v" }),
	}
end

local function MoveDown<T>(List: { T }, First: number, Last: number)
	table.move(List, First, Last, 1)
	for Index = First, Last do
		List[Index] = nil
	end
end

local function Compact(Queue: Queue)
	local First, Last = Queue.First, Queue.Last
	if First > Last then
		Queue.First = 1
		Queue.Last = 0
		return
	end
	local Count = Last - First + 1
	if First <= Count then
		return
	end
	MoveDown(Queue.Deadlines, First, Last)
	MoveDown(Queue.Calls, First, Last)
	MoveDown(Queue.Ids, First, Last)
	MoveDown(Queue.Dones, First, Last)
	Queue.First = 1
	Queue.Last = Count
end

local function Expire(Queue: Queue)
	local Now = os.clock()
	while Queue.First <= Queue.Last do
		local First = Queue.First
		if Queue.Deadlines[First] > Now then
			break
		end
		local Calls, Id, Done = Queue.Calls[First], Queue.Ids[First], Queue.Dones[First]
		Queue.Deadlines[First] = nil
		Queue.Calls[First] = nil
		Queue.Ids[First] = nil
		Queue.Dones[First] = nil
		Queue.First = First + 1
		if Done ~= nil and Calls[Id] == Done then
			Calls[Id] = nil
			Done(false, Future.TIMED_OUT)
		end
	end

	Compact(Queue)
	if Queue.First > Queue.Last then
		Queue.Armed = false
	else
		task.delay(Queue.Deadlines[Queue.First] - Now, Expire, Queue)
	end
end

local function Watch(Seconds: number, Calls: Calls, Id: number, Done: Done): ()
	local Queue = Queues[Seconds]
	if Queue == nil then
		Queue = NewQueue()
		Queues[Seconds] = Queue
	end
	local Last = Queue.Last + 1
	Queue.Last = Last
	Queue.Deadlines[Last] = os.clock() + Seconds
	Queue.Calls[Last] = Calls
	Queue.Ids[Last] = Id
	Queue.Dones[Last] = Done
	if not Queue.Armed then
		Queue.Armed = true
		task.delay(Seconds, Expire, Queue)
	end
end

return table.freeze({
	Watch = Watch,
})
