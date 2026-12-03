--!nocheck
-- Runs a compiled API end to end: the real runtime twice, as the server and as one client, in
-- the stand-in engine (Roblox.luau), with frames carried between them each Step. api.rs writes
-- each side's module and runtime under Server/Net and Client/Net.
--
-- Checks what a game sees: messages both ways and to everyone, handlers receiving their values,
-- middleware that changes, rejects and is removed, middleware on every event, invokes both
-- ways with their results, errors, rejections and timeouts, and a failing handler that does
-- not stop the ones after it.

local Roblox = require("./Roblox")

Roblox.SetSide("Server")
local Server = require("./Server/Net")
Roblox.SetSide("Client")
local Client = require("./Client/Net")
Roblox.SetSide("Server")

local Player = Roblox.LocalPlayer
local _, _, _, task = Roblox.Globals()

local Checked = 0
local function Expect(Condition: boolean, What: string)
	if not Condition then
		error(What, 2)
	end
	Checked += 1
end

local function Same(Got: { any }, Wanted: { any }): boolean
	if Got.n ~= Wanted.n then
		return false
	end
	for Index = 1, Wanted.n do
		if Got[Index] ~= Wanted[Index] then
			return false
		end
	end
	return true
end

local function Show(Values: { any }): string
	local Parts = {}
	for Index = 1, Values.n do
		Parts[Index] = tostring(Values[Index])
	end
	return `({table.concat(Parts, ", ")})`
end

-- Runs one engine frame with the given side current while the test's own code runs.
local function Step()
	Roblox.Step()
end

-- What each handler received, in order.
local Received = {}
local function Record(Name: string)
	return function(...)
		table.insert(Received, { Name = Name, Values = table.pack(...) })
	end
end
local function Take(): { any }
	local Got = Received
	Received = {}
	return Got
end
local function ExpectReceived(Wanted: { { any } }, What: string)
	local Got = Take()
	local Matches = #Got == #Wanted
	for Index, Entry in Wanted do
		local Message = Got[Index]
		Matches = Matches and Message ~= nil and Message.Name == Entry[1]
			and Same(Message.Values, table.pack(table.unpack(Entry, 2)))
	end
	if not Matches then
		local Lines = {}
		for _, Message in Got do
			table.insert(Lines, `{Message.Name}{Show(Message.Values)}`)
		end
		error(`{What}: got {table.concat(Lines, " ")}`, 2)
	end
	Checked += 1
end

-- Messages

Roblox.SetSide("Server")
Server.Hello.On(Record("Hello"))
Roblox.SetSide("Client")
Client.News.On(Record("News"))
Client.Tick.On(Record("Tick"))

Roblox.SetSide("Client")
Client.Hello.Fire("hi", 5)
Client.Hello.Fire("again", 6)
Step()
ExpectReceived({ { "Hello", Player, "hi", 5 }, { "Hello", Player, "again", 6 } }, "the server got the client's messages")

Roblox.SetSide("Server")
Server.News.Fire(Player, "one", 1)
Server.News.FireAll("all", 2)
Server.News.FireExcept(nil, "except", 3)
Server.News.FireList({ Player }, "list", 4)
Server.Tick.FireAll(9)
Step()
ExpectReceived({
	{ "News", "one", 1 },
	{ "News", "all", 2 },
	{ "News", "except", 3 },
	{ "News", "list", 4 },
	{ "Tick", 9 },
}, "the client got the server's messages")

-- Middleware on one message

Roblox.SetSide("Client")
local Seen = {}
local RemoveNews = Client.News.AddMiddleware(function(Call)
	table.insert(Seen, Call.Name)
	Expect(Call.Player == nil, "a client's call has no player")
	if Call.Args.N == 0 then
		Call:Reject("zero")
		return
	end
	Call.Args.Text = Call.Args.Text .. "!"
	Call.Shared.Changed = true
end)
Roblox.SetSide("Server")
Server.News.Fire(Player, "changed", 1)
Server.News.Fire(Player, "rejected", 0)
Step()
ExpectReceived({ { "News", "changed!", 1 } }, "middleware changed one message and rejected the other")
Expect(#Seen == 2 and Seen[1] == "News", "the middleware saw both, by name")

RemoveNews()
Server.News.Fire(Player, "plain", 0)
Step()
ExpectReceived({ { "News", "plain", 0 } }, "a removed middleware no longer runs")

-- Middleware on the server, which sees the player

Roblox.SetSide("Server")
local RemoveHello = Server.Hello.AddMiddleware(function(Call)
	Expect(Call.Player == Player, "a server's call has the sender")
	Call.Args.N += 100
end)
Roblox.SetSide("Client")
Client.Hello.Fire("counted", 1)
Step()
ExpectReceived({ { "Hello", Player, "counted", 101 } }, "server middleware changed the value")
RemoveHello()

-- Middleware on everything a side receives

Roblox.SetSide("Server")
local Everywhere = {}
local RemoveEverywhere = Server.AddMiddleware(function(Call)
	table.insert(Everywhere, Call.Name)
end)
Server.Add.On(function(Sender, A, B)
	return A + B
end)
Roblox.SetSide("Client")
Client.Hello.Fire("everywhere", 1)
local Sum
task.spawn(function()
	Sum = table.pack(Client.Add.Invoke(2, 3):Wait())
end)
Step()
Step()
ExpectReceived({ { "Hello", Player, "everywhere", 1 } }, "the message arrived through middleware on everything")
Expect(Sum ~= nil and Sum[1] == 5, `the invoke through middleware on everything returned {Sum and Show(Sum)}`)
table.sort(Everywhere)
Expect(table.concat(Everywhere, ",") == "Add,Hello", `middleware on everything saw {table.concat(Everywhere, ",")}`)
Roblox.SetSide("Server")
RemoveEverywhere()

-- Invokes

Roblox.SetSide("Client")
Client.Ask.On(function(Question)
	return `answer to {Question}`
end)
Roblox.SetSide("Server")
local Answer
task.spawn(function()
	Answer = table.pack(Server.Ask.Invoke(Player, "q"):Wait())
end)
Step()
Step()
Expect(Answer ~= nil and Answer[1] == "answer to q", `the server's invoke returned {Answer and Show(Answer)}`)

-- Results of every kind: a union, an optional, a field named as a failed call's reason, and
-- none at all.
Roblox.SetSide("Server")
Server.Inspect.On(function(Sender, N)
	if N == 0 then
		return "zero", 0, { Kind = "Point" }, nil
	end
	return "some", N, { Kind = "Circle", Radius = N * 2 }, "noted"
end)
Roblox.SetSide("Client")
Client.Poke.On(function() end)
local Inspected, Point, Poked
task.spawn(function()
	Inspected = table.pack(Client.Inspect.Invoke(7):Wait())
end)
task.spawn(function()
	Point = table.pack(Client.Inspect.Invoke(0):Wait())
end)
Roblox.SetSide("Server")
task.spawn(function()
	Poked = table.pack(Server.Poke.Invoke(Player):Wait())
end)
Step()
Step()
Expect(Inspected ~= nil and Inspected.n == 4 and Inspected[1] == "some" and Inspected[2] == 7
	and Inspected[3].Kind == "Circle" and Inspected[3].Radius == 14 and Inspected[4] == "noted",
	`an invoke with every kind of result returned {Inspected and Show(Inspected)}`)
Expect(Point ~= nil and Point[1] == "zero" and Point[2] == 0 and Point[3].Kind == "Point" and Point[4] == nil,
	`an invoke with a bare variant and no optional returned {Point and Show(Point)}`)
Expect(Poked ~= nil and Poked.n == 0, `an invoke with no results returned {Poked and Show(Poked)}`)

-- An invoke whose handler errors fails, with a reason and a warning.
Roblox.SetSide("Server")
Server.Add.On(function()
	error("no sums today")
end)
Roblox.SetSide("Client")
local Failed = Client.Add.Invoke(1, 1)
Step()
Step()
local IsCancelled, Reason = Failed:Cancelled()
Expect(IsCancelled and Reason == "the handler failed", `a failing handler's invoke ended with {tostring(Reason)}`)
Expect(#Roblox.Warnings > 0 and string.find(Roblox.Warnings[#Roblox.Warnings], "no sums today", 1, true) ~= nil,
	"the failing handler was warned about")

Roblox.SetSide("Server")
Server.Inspect.On(function()
	error("no inspections today")
end)
Roblox.SetSide("Client")
local FailedInspect = Client.Inspect.Invoke(1)
Step()
Step()
IsCancelled, Reason = FailedInspect:Cancelled()
Expect(IsCancelled and Reason == "the handler failed", `a failing Inspect ended with {tostring(Reason)}`)

-- An invoke middleware rejects fails with the rejection's reason.
Roblox.SetSide("Server")
Server.Add.On(function(Sender, A, B)
	return A + B
end)
local RemoveRefusal = Server.Add.AddMiddleware(function(Call)
	Call:Reject("not allowed")
end)
Roblox.SetSide("Client")
local Refused = Client.Add.Invoke(1, 1)
Step()
Step()
IsCancelled, Reason = Refused:Cancelled()
Expect(IsCancelled and Reason == "not allowed", `a rejected invoke ended with {tostring(Reason)}`)
Roblox.SetSide("Server")
RemoveRefusal()

-- An invoke nothing handles fails at once on the other side.
Roblox.SetSide("Server")
Server.Add.On(nil :: any)
Roblox.SetSide("Client")
local Unhandled = Client.Add.Invoke(1, 1)
Step()
Step()
IsCancelled, Reason = Unhandled:Cancelled()
Expect(IsCancelled and Reason == "nothing handles this call", `an unhandled invoke ended with {tostring(Reason)}`)

-- An invoke whose values cannot be written fails at once, with the writer's reason, and sends
-- nothing.
Roblox.SetSide("Client")
local Unwritten = Client.Add.Invoke({} :: any, 1)
IsCancelled, Reason = Unwritten:Cancelled()
Expect(IsCancelled and string.find(tostring(Reason), "number expected", 1, true) ~= nil,
	`an unwritable invoke ended with {tostring(Reason)}`)
Step()
Step()
ExpectReceived({}, "an unwritable invoke sent nothing")

-- An invoke with no answer times out.
Roblox.SetSide("Client")
local Unanswered = Client.Add.Invoke(1, 1)
Roblox.Advance(31)
IsCancelled, Reason = Unanswered:Cancelled()
Expect(IsCancelled and Reason == "Future timed out", `an unanswered invoke ended with {tostring(Reason)}`)
Step()
Step()

-- A failing handler does not stop the next message's.

Roblox.SetSide("Client")
local Before = #Roblox.Errors
Client.News.On(function(Text)
	if Text == "fail" then
		error("handler failed on purpose")
	end
	table.insert(Received, { Name = "News", Values = table.pack(Text) })
end)
Roblox.SetSide("Server")
Server.News.Fire(Player, "fail", 1)
Server.News.Fire(Player, "after", 2)
Step()
ExpectReceived({ { "News", "after" } }, "the message after a failing handler arrived")
Expect(#Roblox.Errors == Before + 1 and string.find(Roblox.Errors[#Roblox.Errors], "on purpose", 1, true) ~= nil,
	"the failing handler's error was raised")

-- The same for a message that never had middleware, whose handler runs without a record.
Roblox.SetSide("Client")
Client.Tick.On(function(N)
	if N == 13 then
		error("unlucky tick")
	end
	table.insert(Received, { Name = "Tick", Values = table.pack(N) })
end)
Roblox.SetSide("Server")
Server.Tick.FireAll(13)
Server.Tick.FireAll(14)
Step()
ExpectReceived({ { "Tick", 14 } }, "the tick after a failing handler arrived")
Expect(#Roblox.Errors == Before + 2 and string.find(Roblox.Errors[#Roblox.Errors], "unlucky tick", 1, true) ~= nil,
	"the failing tick handler's error was raised")

print(`ok api: {Checked} checks passed`)
