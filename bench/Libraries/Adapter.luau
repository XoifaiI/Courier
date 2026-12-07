--!strict

--[=[
	Adapter: what every library's adapter shares. An adapter gives a run one Library: Fire, a
	function per event that sends one message from the client, On, which listens for an event on
	the server and hands the handler the sender and the event's values in field order, and Form,
	the shape the library's messages take (Tests.Shape makes a message that shape once, before
	it is sent).

	Fire takes a message, the event's values in field order with n set. Picker builds the
	function that takes a table's values out in order, one written for each count of values, so
	a send costs the same extra call in every library and no table is made on the way.

	Return type: the Adapter module
	Example usage:
		return Adapter.Generated(Net, { Columns = true })
--]=]

local RunService = game:GetService("RunService")

local Tests = require("../Tests")

export type Library = {
	Form: Tests.Form,
	Fire: { [string]: (Message: Tests.Message) -> () },
	On: (Event: string, Handler: (Player, ...any) -> ()) -> (),
}

type Picker = (Values: { [any]: any }) -> ...any

local Adapter = {}

function Adapter.Picker(Keys: { any }): Picker
	local A, B, C, D, E, F = Keys[1], Keys[2], Keys[3], Keys[4], Keys[5], Keys[6]
	local Count = #Keys
	if Count == 1 then
		return function(Values)
			return Values[A]
		end
	elseif Count == 2 then
		return function(Values)
			return Values[A], Values[B]
		end
	elseif Count == 3 then
		return function(Values)
			return Values[A], Values[B], Values[C]
		end
	elseif Count == 4 then
		return function(Values)
			return Values[A], Values[B], Values[C], Values[D]
		end
	elseif Count == 5 then
		return function(Values)
			return Values[A], Values[B], Values[C], Values[D], Values[E]
		end
	elseif Count == 6 then
		return function(Values)
			return Values[A], Values[B], Values[C], Values[D], Values[E], Values[F]
		end
	end
	error(`Adapter: no picker for {Count} values`)
end

function Adapter.Positions(Event: Tests.Event): Picker
	local Keys = {}
	for Position in Event.Fields do
		Keys[Position] = Position
	end
	return Adapter.Picker(Keys)
end

function Adapter.Generated(Net: any, Form: Tests.Form): Library
	local Fire: { [string]: (Message: Tests.Message) -> () } = {}
	for _, Event in Tests.Events do
		local Send = Net[Event.Name].Fire
		local Values = Adapter.Positions(Event)
		Fire[Event.Name] = function(Message: Tests.Message)
			Send(Values(Message))
		end
	end
	return {
		Form = Form,
		Fire = Fire,
		On = function(Event: string, Handler: (Player, ...any) -> ())
			Net[Event].On(Handler)
		end,
	}
end

function Adapter.GeneratedFolder(Folder: Instance): Library
	local Side = if RunService:IsServer() then "Server" else "Client"
	local Module = Folder:FindFirstChild(Side)
	assert(Module and Module:IsA("ModuleScript"), `Bench: {Folder.Name} has no {Side} module`)
	return Adapter.Generated(require(Module) :: any, {})
end

return Adapter
