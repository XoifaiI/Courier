--!nocheck
-- The round trip harness. round_trip.rs puts NAME, SEED, ROUNDS, EVENTS (each event's fields as
-- type descriptions) and GENERATED (the codec module's source) above this text.
--
-- luau.exe has no Roblox types and its buffer library is read only, so the module runs in an
-- environment with small stand-ins: Vector3, CFrame (position and quaternion), InstanceHandle,
-- fake instances, and the vector buffer functions. Values are compared with what the schema
-- promises (a quantized float within half a step, a rotation within its degrees), not with
-- what the generated code computes.

local RealTypeof = typeof

local function Typeof(Value: any): string
	local Meta = getmetatable(Value)
	if type(Meta) == "table" and rawget(Meta, "__type") then
		return Meta.__type
	end
	return RealTypeof(Value)
end

local VectorMeta = { __type = "Vector3" }
VectorMeta.__index = VectorMeta

local Vector3 = {}

function Vector3.new(X: number?, Y: number?, Z: number?)
	return setmetatable({ X = X or 0, Y = Y or 0, Z = Z or 0 }, VectorMeta)
end

Vector3.zero = Vector3.new(0, 0, 0)

function VectorMeta.__add(A, B)
	return Vector3.new(A.X + B.X, A.Y + B.Y, A.Z + B.Z)
end

function VectorMeta.__sub(A, B)
	return Vector3.new(A.X - B.X, A.Y - B.Y, A.Z - B.Z)
end

function VectorMeta.__mul(A, B)
	if type(A) == "number" then
		A, B = B, A
	end
	if type(B) == "number" then
		return Vector3.new(A.X * B, A.Y * B, A.Z * B)
	end
	return Vector3.new(A.X * B.X, A.Y * B.Y, A.Z * B.Z)
end

function VectorMeta.__eq(A, B)
	return A.X == B.X and A.Y == B.Y and A.Z == B.Z
end

local CFrameMeta = { __type = "CFrame" }
CFrameMeta.__index = CFrameMeta

local CFrame = {}

-- Like Roblox's CFrame.new(x, y, z, qX, qY, qZ, qW): the quaternion is normalized.
function CFrame.new(X: number?, Y: number?, Z: number?, QX: number?, QY: number?, QZ: number?, QW: number?)
	if QX == nil then
		QX, QY, QZ, QW = 0, 0, 0, 1
	end
	local Length = math.sqrt(QX * QX + QY * QY + QZ * QZ + QW * QW)
	if Length > 0 then
		QX, QY, QZ, QW = QX / Length, QY / Length, QZ / Length, QW / Length
	end
	return setmetatable({ X = X or 0, Y = Y or 0, Z = Z or 0, QX = QX, QY = QY, QZ = QZ, QW = QW }, CFrameMeta)
end

function CFrameMeta:GetComponents()
	local X, Y, Z, W = self.QX, self.QY, self.QZ, self.QW
	return self.X,
		self.Y,
		self.Z,
		1 - 2 * (Y * Y + Z * Z),
		2 * (X * Y - Z * W),
		2 * (X * Z + Y * W),
		2 * (X * Y + Z * W),
		1 - 2 * (X * X + Z * Z),
		2 * (Y * Z - X * W),
		2 * (X * Z - Y * W),
		2 * (Y * Z + X * W),
		1 - 2 * (X * X + Y * Y)
end

local HandleMeta = { __type = "InstanceHandle" }
HandleMeta.__index = HandleMeta

function HandleMeta:Get()
	return self.Value
end

local InstanceHandle = {}

function InstanceHandle.new(Value: any)
	return setmetatable({ Value = Value }, HandleMeta)
end

local InstanceMeta = { __type = "Instance" }
InstanceMeta.__index = InstanceMeta

local CLASS_PARENTS = {
	Part = { "BasePart", "PVInstance" },
	Folder = {},
}

function InstanceMeta:IsA(Class: string): boolean
	if Class == "Instance" or Class == self.ClassName then
		return true
	end
	return table.find(CLASS_PARENTS[self.ClassName] or {}, Class) ~= nil
end

local function NewInstance(ClassName: string)
	return setmetatable({ ClassName = ClassName }, InstanceMeta)
end

local Buffer = setmetatable({
	readvectorf32x3 = function(Source: buffer, Offset: number)
		return Vector3.new(
			buffer.readf32(Source, Offset),
			buffer.readf32(Source, Offset + 4),
			buffer.readf32(Source, Offset + 8)
		)
	end,
	writevectorf32x3 = function(Target: buffer, Offset: number, Value)
		buffer.writef32(Target, Offset, Value.X)
		buffer.writef32(Target, Offset + 4, Value.Y)
		buffer.writef32(Target, Offset + 8, Value.Z)
	end,
}, { __index = buffer })

local Environment = setmetatable({
	Vector3 = Vector3,
	CFrame = CFrame,
	InstanceHandle = InstanceHandle,
	typeof = Typeof,
	buffer = Buffer,
}, { __index = getfenv(1) })

local Chunk, Problem = loadstring(GENERATED, "=" .. NAME)
assert(Chunk, Problem)
setfenv(Chunk, Environment)
local Codec = Chunk()

math.randomseed(SEED)

-- Values

local F32_SCRATCH = buffer.create(4)

local function F32(Value: number): number
	buffer.writef32(F32_SCRATCH, 0, Value)
	return buffer.readf32(F32_SCRATCH, 0)
end

local function Chance(Probability: number): boolean
	return math.random() < Probability
end

local function Pick(List)
	return List[math.random(1, #List)]
end

local function Between(Min: number, Max: number): number
	return math.floor(math.random() * (Max - Min + 1)) + Min
end

local function Length(Min: number, Max: number?, Usual: number, Rare: number): number
	if Chance(0.1) then
		return Min
	end
	if Max and Chance(0.1) then
		return Max
	end
	local Cap = if Chance(0.04) then Rare else Usual
	if Max then
		Cap = math.min(Cap, Max)
	end
	return Between(Min, math.max(Min, Cap))
end

local function Steps(Type): number
	return math.ceil((Type.Max - Type.Min) / Type.Step - 1e-9)
end

local function RandomBytes(Count: number): string
	local Bytes = buffer.create(Count)
	for Index = 0, Count - 1 do
		buffer.writeu8(Bytes, Index, math.random(0, 255))
	end
	return buffer.tostring(Bytes)
end

local function RandomQuantized(Type, OnGrid: boolean): number
	if OnGrid or Chance(0.3) then
		return Between(0, Steps(Type)) * Type.Step + Type.Min
	end
	if Chance(0.1) then
		return Type.Max
	end
	return Type.Min + math.random() * (Type.Max - Type.Min)
end

local function RandomF32(): number
	if Chance(0.1) then
		return 0
	end
	local Sign = if Chance(0.5) then -1 else 1
	return F32(Sign * math.random() * 10 ^ math.random(-40, 37))
end

local function RandomF64(): number
	local Sign = if Chance(0.5) then -1 else 1
	return Sign * math.random() * 10 ^ math.random(-300, 300)
end

local function RandomRotation(X: number, Y: number, Z: number)
	if Chance(0.1) then
		return CFrame.new(X, Y, Z)
	end
	local QX, QY, QZ, QW = math.random() * 2 - 1, math.random() * 2 - 1, math.random() * 2 - 1, math.random() * 2 - 1
	return CFrame.new(X, Y, Z, QX, QY, QZ, QW)
end

local Generate

local function GenerateFields(Fields, Into)
	for _, Field in Fields do
		Into[Field.Name] = Generate(Field.Type)
	end
	return Into
end

local function KeySpace(Type): number
	if Type.Kind == "bool" then
		return 2
	elseif Type.Kind == "enum" then
		return #Type.Values
	elseif Type.Kind == "int" then
		return Type.Max - Type.Min + 1
	elseif Type.Kind == "float" then
		return Steps(Type) + 1
	end
	return math.huge
end

local function GenerateKey(Type)
	if Type.Kind == "float" then
		return RandomQuantized(Type, true)
	end
	return Generate(Type)
end

function Generate(Type)
	local Kind = Type.Kind
	if Kind == "bool" then
		return Chance(0.5)
	elseif Kind == "int" then
		if Chance(0.1) then
			return Type.Min
		elseif Chance(0.1) then
			return Type.Max
		end
		return Between(Type.Min, Type.Max)
	elseif Kind == "float" then
		return RandomQuantized(Type, false)
	elseif Kind == "f32" then
		return RandomF32()
	elseif Kind == "f64" then
		return RandomF64()
	elseif Kind == "vector" then
		return Vector3.new(RandomQuantized(Type, false), RandomQuantized(Type, false), RandomQuantized(Type, false))
	elseif Kind == "realvector" then
		return Vector3.new(RandomF32(), RandomF32(), RandomF32())
	elseif Kind == "rotation" then
		return RandomRotation(0, 0, 0)
	elseif Kind == "cframe" then
		return RandomRotation(RandomQuantized(Type, false), RandomQuantized(Type, false), RandomQuantized(Type, false))
	elseif Kind == "enum" then
		return Pick(Type.Values)
	elseif Kind == "struct" then
		return GenerateFields(Type.Fields, {})
	elseif Kind == "union" then
		local Variant = Pick(Type.Variants)
		return GenerateFields(Variant.Fields, { Kind = Variant.Name })
	elseif Kind == "optional" then
		if Chance(0.3) then
			return nil
		end
		return Generate(Type.Inner)
	elseif Kind == "array" then
		local Count = Length(Type.Min, Type.Max, 40, 400)
		local Items = table.create(Count)
		for Index = 1, Count do
			Items[Index] = Generate(Type.Element)
		end
		return Items
	elseif Kind == "map" then
		local Count = math.min(Length(Type.Min, Type.Max, 20, 200), KeySpace(Type.Key))
		local Entries = {}
		local Held = 0
		local Attempts = 0
		while Held < Count and Attempts < Count * 50 do
			Attempts += 1
			local Key = GenerateKey(Type.Key)
			if Entries[Key] == nil then
				Entries[Key] = Generate(Type.Value)
				Held += 1
			end
		end
		assert(Held >= Type.Min, "could not find enough distinct map keys")
		return Entries
	elseif Kind == "string" then
		return RandomBytes(Length(Type.Min, Type.Max, 30, 3000))
	elseif Kind == "buffer" then
		return buffer.fromstring(RandomBytes(Length(Type.Min, Type.Max, 30, 3000)))
	elseif Kind == "instance" then
		if Type.Class == "BasePart" then
			return NewInstance("Part")
		end
		return NewInstance(Type.Class or Pick({ "Part", "Folder" }))
	elseif Kind == "handle" then
		return InstanceHandle.new(NewInstance("Folder"))
	end
	error(`no generator for {Kind}`)
end

-- Comparing what was sent with what arrived

local function Show(Value: any): string
	if type(Value) == "string" then
		return string.format("%q", if #Value > 40 then Value:sub(1, 40) .. "..." else Value)
	elseif Typeof(Value) == "Vector3" then
		return `Vector3({Value.X}, {Value.Y}, {Value.Z})`
	elseif Typeof(Value) == "CFrame" then
		return `CFrame({Value.X}, {Value.Y}, {Value.Z}; {Value.QX}, {Value.QY}, {Value.QZ}, {Value.QW})`
	elseif type(Value) == "buffer" then
		return `buffer({buffer.len(Value)})`
	elseif type(Value) == "table" then
		return `{Typeof(Value)} {tostring(Value)}`
	end
	return tostring(Value)
end

local function Mismatch(Path: string, Expected: any, Actual: any): string
	return `{Path}: sent {Show(Expected)}, received {Show(Actual)}`
end

local function CloseQuantized(Type, Expected: number, Actual: number): boolean
	return type(Actual) == "number" and math.abs(Expected - Actual) <= Type.Step * 0.5 + 1e-9 * math.max(1, math.abs(Expected))
end

local function AngleDegrees(A, B): number
	local Dot = math.abs(A.QX * B.QX + A.QY * B.QY + A.QZ * B.QZ + A.QW * B.QW)
	return math.deg(2 * math.acos(math.min(1, Dot)))
end

local Compare

local function CompareFields(Fields, Expected, Actual, Path: string): string?
	for _, Field in Fields do
		local Problem = Compare(Field.Type, Expected[Field.Name], Actual[Field.Name], `{Path}.{Field.Name}`)
		if Problem then
			return Problem
		end
	end
	return nil
end

local function CompareAxes(Type, Expected, Actual, Path: string): string?
	for _, Axis in { "X", "Y", "Z" } do
		if not CloseQuantized(Type, Expected[Axis], Actual[Axis]) then
			return Mismatch(`{Path}.{Axis}`, Expected[Axis], Actual[Axis])
		end
	end
	return nil
end

function Compare(Type, Expected: any, Actual: any, Path: string): string?
	local Kind = Type.Kind
	if Kind == "optional" then
		if Expected == nil or Actual == nil then
			return if Expected == Actual then nil else Mismatch(Path, Expected, Actual)
		end
		return Compare(Type.Inner, Expected, Actual, Path)
	elseif Kind == "bool" or Kind == "int" or Kind == "enum" or Kind == "f64" or Kind == "string" then
		return if Expected == Actual then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "instance" or Kind == "handle" then
		return if rawequal(Expected, Actual) then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "float" then
		return if CloseQuantized(Type, Expected, Actual) then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "f32" then
		return if F32(Expected) == Actual then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "buffer" then
		local Same = type(Actual) == "buffer" and buffer.tostring(Expected) == buffer.tostring(Actual)
		return if Same then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "vector" then
		if Typeof(Actual) ~= "Vector3" then
			return Mismatch(Path, Expected, Actual)
		end
		return CompareAxes(Type, Expected, Actual, Path)
	elseif Kind == "realvector" then
		local Same = Typeof(Actual) == "Vector3"
			and Actual.X == F32(Expected.X)
			and Actual.Y == F32(Expected.Y)
			and Actual.Z == F32(Expected.Z)
		return if Same then nil else Mismatch(Path, Expected, Actual)
	elseif Kind == "rotation" or Kind == "cframe" then
		if Typeof(Actual) ~= "CFrame" then
			return Mismatch(Path, Expected, Actual)
		end
		local Angle = AngleDegrees(Expected, Actual)
		if Angle > Type.Degrees + 1e-6 then
			return `{Path}: rotation off by {Angle} degrees, more than the schema's {Type.Degrees}`
		end
		if Kind == "cframe" then
			return CompareAxes(Type, Expected, Actual, Path)
		end
		return nil
	elseif Kind == "struct" then
		if type(Actual) ~= "table" then
			return Mismatch(Path, Expected, Actual)
		end
		return CompareFields(Type.Fields, Expected, Actual, Path)
	elseif Kind == "union" then
		if type(Actual) ~= "table" or Actual.Kind ~= Expected.Kind then
			return Mismatch(`{Path}.Kind`, Expected.Kind, Actual and Actual.Kind)
		end
		for _, Variant in Type.Variants do
			if Variant.Name == Expected.Kind then
				return CompareFields(Variant.Fields, Expected, Actual, Path)
			end
		end
		return `{Path}: no variant {Expected.Kind}`
	elseif Kind == "array" then
		if type(Actual) ~= "table" or #Actual ~= #Expected then
			return `{Path}: sent {#Expected} items, received {if type(Actual) == "table" then #Actual else Show(Actual)}`
		end
		for Index, Item in Expected do
			local Problem = Compare(Type.Element, Item, Actual[Index], `{Path}[{Index}]`)
			if Problem then
				return Problem
			end
		end
		return nil
	elseif Kind == "map" then
		if type(Actual) ~= "table" then
			return Mismatch(Path, Expected, Actual)
		end
		local Sent, Received = 0, 0
		for Key, Value in Expected do
			Sent += 1
			local Problem = Compare(Type.Value, Value, Actual[Key], `{Path}[{Show(Key)}]`)
			if Problem then
				return Problem
			end
		end
		for _ in Actual do
			Received += 1
		end
		return if Sent == Received then nil else `{Path}: sent {Sent} entries, received {Received}`
	end
	error(`no comparison for {Kind}`)
end

-- What a reader may hand a handler, whatever frame it was given

local Valid

local function Finite(Value: any): boolean
	return type(Value) == "number" and Value == Value and math.abs(Value) < math.huge
end

local function ValidQuantized(Type, Value: any): boolean
	local Top = Type.Min + Steps(Type) * Type.Step
	local Slack = 1e-9 * math.max(1, math.abs(Top))
	return Finite(Value) and Value >= Type.Min - Slack and Value <= Top + Slack
end

local function Invalid(Path: string, Value: any, Why: string): string
	return `{Path}: a handler received {Show(Value)}, {Why}`
end

local function ValidFields(Fields, Value, Path: string, Strict: boolean): string?
	for _, Field in Fields do
		local Problem = Valid(Field.Type, Value[Field.Name], `{Path}.{Field.Name}`, Strict)
		if Problem then
			return Problem
		end
	end
	return nil
end

-- Strict is true on the server, which checks what clients send more closely than the client
-- checks the server (an Instance's class, for one).
function Valid(Type, Value: any, Path: string, Strict: boolean): string?
	local Kind = Type.Kind
	if Kind == "optional" then
		return if Value == nil then nil else Valid(Type.Inner, Value, Path, Strict)
	elseif Kind == "bool" then
		return if type(Value) == "boolean" then nil else Invalid(Path, Value, "not a boolean")
	elseif Kind == "int" then
		local Fits = Finite(Value) and Value == math.floor(Value) and Value >= Type.Min and Value <= Type.Max
		return if Fits then nil else Invalid(Path, Value, `outside {Type.Min}..{Type.Max}`)
	elseif Kind == "float" then
		return if ValidQuantized(Type, Value) then nil else Invalid(Path, Value, "outside the float's range")
	elseif Kind == "f32" or Kind == "f64" then
		return if Finite(Value) then nil else Invalid(Path, Value, "not a finite number")
	elseif Kind == "vector" or Kind == "realvector" then
		if Typeof(Value) ~= "Vector3" then
			return Invalid(Path, Value, "not a Vector3")
		end
		for _, Axis in { "X", "Y", "Z" } do
			local Fits = if Kind == "vector" then ValidQuantized(Type, Value[Axis]) else Finite(Value[Axis])
			if not Fits then
				return Invalid(`{Path}.{Axis}`, Value[Axis], "outside the vector's range")
			end
		end
		return nil
	elseif Kind == "rotation" or Kind == "cframe" then
		if Typeof(Value) ~= "CFrame" then
			return Invalid(Path, Value, "not a CFrame")
		end
		for _, Part in { "X", "Y", "Z", "QX", "QY", "QZ", "QW" } do
			if not Finite(Value[Part]) then
				return Invalid(`{Path}.{Part}`, Value[Part], "not finite")
			end
		end
		if Kind == "cframe" then
			for _, Axis in { "X", "Y", "Z" } do
				if not ValidQuantized(Type, Value[Axis]) then
					return Invalid(`{Path}.{Axis}`, Value[Axis], "outside the position's range")
				end
			end
		end
		return nil
	elseif Kind == "enum" then
		return if table.find(Type.Values, Value) then nil else Invalid(Path, Value, "not a value of the enum")
	elseif Kind == "struct" then
		if type(Value) ~= "table" then
			return Invalid(Path, Value, "not a table")
		end
		return ValidFields(Type.Fields, Value, Path, Strict)
	elseif Kind == "union" then
		if type(Value) ~= "table" then
			return Invalid(Path, Value, "not a table")
		end
		for _, Variant in Type.Variants do
			if Variant.Name == Value.Kind then
				return ValidFields(Variant.Fields, Value, Path, Strict)
			end
		end
		return Invalid(`{Path}.Kind`, Value.Kind, "not a variant of the union")
	elseif Kind == "array" then
		if type(Value) ~= "table" then
			return Invalid(Path, Value, "not a table")
		end
		local Count = #Value
		-- A list of Instances drops the ones that no longer exist, so it may be shorter.
		local Short = Count < Type.Min and Type.Element.Kind ~= "instance"
		if Short or (Type.Max and Count > Type.Max) then
			return Invalid(Path, Value, `{Count} items, outside {Type.Min}..{Type.Max or "any"}`)
		end
		for Index = 1, Count do
			local Problem = Valid(Type.Element, Value[Index], `{Path}[{Index}]`, Strict)
			if Problem then
				return Problem
			end
		end
		return nil
	elseif Kind == "map" then
		if type(Value) ~= "table" then
			return Invalid(Path, Value, "not a table")
		end
		local Count = 0
		for Key, Item in Value do
			Count += 1
			local Problem = Valid(Type.Key, Key, `{Path} key`, Strict)
				or Valid(Type.Value, Item, `{Path}[{Show(Key)}]`, Strict)
			if Problem then
				return Problem
			end
		end
		-- Only the maximum is checked: a frame may repeat a key, which leaves fewer entries
		-- than were counted on the wire.
		if Type.Max and Count > Type.Max then
			return Invalid(Path, Value, `{Count} entries, more than {Type.Max}`)
		end
		return nil
	elseif Kind == "string" or Kind == "buffer" then
		local Size = if Kind == "string" and type(Value) == "string"
			then #Value
			elseif Kind == "buffer" and type(Value) == "buffer" then buffer.len(Value)
			else nil
		if Size == nil or Size < Type.Min or (Type.Max and Size > Type.Max) then
			return Invalid(Path, Value, `not a {Kind} of {Type.Min}..{Type.Max or "any"} bytes`)
		end
		return nil
	elseif Kind == "instance" then
		if Value == nil then
			return nil
		end
		if Typeof(Value) ~= "Instance" then
			return Invalid(Path, Value, "not an Instance")
		end
		if Strict and Type.Class and not Value:IsA(Type.Class) then
			return Invalid(Path, Value, `not a {Type.Class}`)
		end
		return nil
	elseif Kind == "handle" then
		return if Typeof(Value) == "InstanceHandle" then nil else Invalid(Path, Value, "not an InstanceHandle")
	end
	error(`no check for {Kind}`)
end

-- Frames

local SENDER = { Name = "Sender" }
local STREAM_BYTES = 4 * 1024 * 1024

local Delivered = {}

for _, Event in EVENTS do
	local Handlers = if Event.FromClient then Codec.ServerHandlers else Codec.ClientHandlers
	Handlers[Event.Name] = function(...)
		table.insert(Delivered, { Event = Event, Arguments = table.pack(...) })
	end
end

local function Read(FromClient: boolean, Frame: buffer, Instances: { any }?): boolean
	table.clear(Delivered)
	if FromClient then
		return Codec.ReadOnServer(Frame, SENDER, Instances)
	end
	return Codec.ReadOnClient(Frame, Instances)
end

-- The fields a handler received, without the sender the server is also given.
local function ReceivedFields(Message)
	local Arguments = Message.Arguments
	local First = if Message.Event.FromClient then 2 else 1
	return Arguments, First
end

local function Write(Stream, Event)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
	end
	Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
	return { Event = Event, Values = Values }
end

local function Fail(Round: number, Problem: string)
	error(`{NAME}, seed {SEED}, round {Round}: {Problem}`, 0)
end

local function CheckDelivered(Round: number, Sent)
	if #Delivered ~= #Sent then
		Fail(Round, `sent {#Sent} messages, handlers received {#Delivered}`)
	end
	for Index, Message in Sent do
		local Received = Delivered[Index]
		if Received.Event ~= Message.Event then
			Fail(Round, `message {Index} was {Message.Event.Name}, read as {Received.Event.Name}`)
		end
		local Arguments, First = ReceivedFields(Received)
		if Message.Event.FromClient and Arguments[1] ~= SENDER then
			Fail(Round, `{Message.Event.Name} did not pass the sender first`)
		end
		for FieldIndex, Field in Message.Event.Fields do
			local Path = `{Message.Event.Name}.{Field.Name}`
			local Problem = Compare(Field.Type, Message.Values[FieldIndex], Arguments[First + FieldIndex - 1], Path)
			if Problem then
				Fail(Round, Problem)
			end
		end
	end
end

local function Damage(Frame: buffer): buffer
	local Size = buffer.len(Frame)
	local Choice = math.random(1, 4)
	if Choice == 1 and Size > 0 then
		local Copy = buffer.create(Size)
		buffer.copy(Copy, 0, Frame)
		for _ = 1, math.random(1, 3) do
			local At = math.random(0, Size - 1)
			buffer.writeu8(Copy, At, bit32.bxor(buffer.readu8(Copy, At), bit32.lshift(1, math.random(0, 7))))
		end
		return Copy
	elseif Choice == 2 and Size > 0 then
		local Cut = math.random(0, Size - 1)
		local Copy = buffer.create(Cut)
		buffer.copy(Copy, 0, Frame, 0, Cut)
		return Copy
	elseif Choice == 3 then
		local Extra = math.random(1, 16)
		local Copy = buffer.create(Size + Extra)
		buffer.copy(Copy, 0, Frame)
		for Index = Size, Size + Extra - 1 do
			buffer.writeu8(Copy, Index, math.random(0, 255))
		end
		return Copy
	end
	return buffer.fromstring(RandomBytes(math.random(0, 64)))
end

local function DamageInstances(Instances: { any }?): { any }?
	if Instances == nil or Chance(0.5) then
		return Instances
	end
	local Copy = table.clone(Instances)
	for Index in Copy do
		if Chance(0.3) then
			Copy[Index] = Pick({ "text", 12, true, NewInstance("Folder"), InstanceHandle.new(NewInstance("Folder")) })
		end
	end
	return Copy
end

local function CheckDamaged(Round: number, FromClient: boolean, Frame: buffer, Instances: { any }?)
	local Damaged = Damage(Frame)
	local Worked, Problem = pcall(Read, FromClient, Damaged, DamageInstances(Instances))
	if not Worked then
		Fail(Round, `a reader raised an error on a damaged frame instead of refusing it: {Problem}`)
	end
	for _, Message in Delivered do
		local Arguments, First = ReceivedFields(Message)
		for FieldIndex, Field in Message.Event.Fields do
			local Path = `{Message.Event.Name}.{Field.Name}`
			local Invalid = Valid(Field.Type, Arguments[First + FieldIndex - 1], Path, FromClient)
			if Invalid then
				Fail(Round, `from a damaged frame, {Invalid}`)
			end
		end
	end
end

local function EventsFrom(FromClient: boolean)
	local Found = {}
	for _, Event in EVENTS do
		if Event.FromClient == FromClient then
			table.insert(Found, Event)
		end
	end
	return Found
end

local Sides = {}
for _, FromClient in { false, true } do
	local Events = EventsFrom(FromClient)
	if #Events > 0 then
		table.insert(Sides, { FromClient = FromClient, Events = Events })
	end
end

local Messages, DamagedFrames = 0, 0

for Round = 1, ROUNDS do
	local Side = Pick(Sides)
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Sent = {}
	for _ = 1, math.random(1, 5) do
		table.insert(Sent, Write(Stream, Pick(Side.Events)))
	end
	if Chance(0.3) then
		local Appended = Codec.NewStream(STREAM_BYTES)
		for _ = 1, math.random(1, 3) do
			table.insert(Sent, Write(Appended, Pick(Side.Events)))
		end
		Codec.Append(Stream, Appended)
	end
	local Frame, Instances = Codec.Finish(Stream)

	local Worked, Accepted = pcall(Read, Side.FromClient, Frame, Instances)
	if not Worked then
		Fail(Round, `a reader raised an error on a good frame: {Accepted}`)
	end
	if not Accepted then
		Fail(Round, "a reader refused a good frame")
	end
	CheckDelivered(Round, Sent)
	Messages += #Sent

	-- Only the server defends itself: a client trusts what the server sends.
	if Side.FromClient then
		for _ = 1, 10 do
			CheckDamaged(Round, Side.FromClient, Frame, Instances)
			DamagedFrames += 1
		end
	end
end

print(`ok {NAME}: {Messages} messages round tripped, {DamagedFrames} damaged frames read safely`)
