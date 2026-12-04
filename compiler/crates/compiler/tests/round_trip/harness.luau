--!nocheck
-- The round trip harness. round_trip.rs puts NAME, SEED, ROUNDS and EVENTS (each event's fields
-- as type descriptions) above this text, and writes the codec module beside it as Codec.luau.
--
-- The module is required, so luau.exe compiles it as Roblox does: at -O2, and with --codegen
-- its @native functions to machine code. What luau.exe lacks comes from Shims.luau. Values are
-- compared with what the schema promises (a quantized float within half a step, a rotation
-- within its degrees), not with what the generated code computes.

local Shims = require("./Shims")
local Vector3 = Shims.Vector3
local CFrame = Shims.CFrame
local InstanceHandle = Shims.InstanceHandle
local Typeof = Shims.Typeof
local NewInstance = Shims.NewInstance
local Codec = require("./Codec")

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

-- Count bytes of valid UTF-8: characters of one to four bytes, none a surrogate.
-- Count characters of ASCII, often runs of one, which pack to repeating bytes.
local function RandomAscii(Count: number): string
	if Chance(0.2) then
		return string.rep(string.char(math.random(0, 0x7F)), Count)
	end
	local Bytes = buffer.create(Count)
	for Index = 0, Count - 1 do
		buffer.writeu8(Bytes, Index, math.random(0, 0x7F))
	end
	return buffer.tostring(Bytes)
end

local function RandomText(Count: number): string
	local Characters = {}
	local Left = Count
	while Left > 0 do
		local Size = math.random(1, math.min(4, Left))
		local Code
		if Size == 1 then
			Code = math.random(0, 0x7F)
		elseif Size == 2 then
			Code = math.random(0x80, 0x7FF)
		elseif Size == 3 then
			Code = math.random(0x800, 0xFFFF - 0x800)
			if Code >= 0xD800 then
				Code += 0x800
			end
		else
			Code = math.random(0x10000, 0x10FFFF)
		end
		table.insert(Characters, utf8.char(Code))
		Left -= Size
	end
	return table.concat(Characters)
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

-- A direction of any length: often an axis or on the octahedron's seams, where its
-- coordinates fold, else anywhere.
local function RandomDirection()
	local Scale = 10 ^ math.random(-3, 3)
	if Chance(0.2) then
		local Axis = { 0, 0, 0 }
		Axis[math.random(1, 3)] = if Chance(0.5) then -Scale else Scale
		return Vector3.new(Axis[1], Axis[2], Axis[3])
	end
	local X, Y, Z = math.random() * 2 - 1, math.random() * 2 - 1, math.random() * 2 - 1
	if Chance(0.2) then
		Z = 0
	end
	if X == 0 and Y == 0 and Z == 0 then
		X = 1
	end
	return Vector3.new(X * Scale, Y * Scale, Z * Scale)
end

local function Magnitude(Value): number
	return math.sqrt(Value.X * Value.X + Value.Y * Value.Y + Value.Z * Value.Z)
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

-- Whether a value of this type is sent without bits: only instances, which travel beside the
-- frame.
function TakesNoBits(Type): boolean
	if Type.Kind == "instance" or Type.Kind == "handle" then
		return true
	elseif Type.Kind == "struct" then
		for _, Field in Type.Fields do
			if not TakesNoBits(Field.Type) then
				return false
			end
		end
		return true
	end
	return false
end

-- A list held as columns (`@soa`) is a struct of lists, one per field of its struct items.
-- The checks below see it as the list of items it stands for: RowsOf gives that list's type,
-- ToRows its items, and ToColumns turns items back into columns.
local function RowsOf(Type)
	local Rows = table.clone(Type)
	Rows.Columns = false
	Rows.View = false
	return Rows
end

-- The items a received view (`@view`) reads, or nil and why when it is not a view, an item
-- cannot be read, or an index outside it reads anything.
local function FromView(Element, View: any): ({ any }?, string?)
	if type(View) ~= "table" or type(View.Count) ~= "number" or type(View.Read) ~= "function" then
		return nil, `a {typeof(View)} is not a view`
	end
	local Items = table.create(View.Count)
	for Index = 1, View.Count do
		local Read = table.pack(pcall(View.Read, Index))
		if not Read[1] then
			return nil, `item {Index} could not be read: {Read[2]}`
		end
		if Element.Kind == "struct" then
			local Item = {}
			for FieldIndex, Field in Element.Fields do
				Item[Field.Name] = Read[FieldIndex + 1]
			end
			Items[Index] = Item
		else
			Items[Index] = Read[2]
		end
	end
	for _, Outside in { 0, View.Count + 1, 0.5, View.Count + 0.5 } do
		local Worked, Problem = pcall(View.Read, Outside)
		if Worked or not string.find(Problem, "Courier: a view's index must be", 1, true) then
			return nil, `reading item {Outside} of {View.Count} did not raise the index error: {Problem}`
		end
	end
	return Items, nil
end

local function ToColumns(Element, Items)
	local Columns = {}
	for _, Field in Element.Fields do
		local Column = table.create(#Items)
		for Index, Item in Items do
			Column[Index] = Item[Field.Name]
		end
		Columns[Field.Name] = Column
	end
	return Columns
end

-- The items of Columns, or nil and why when its columns are missing or differ in length.
local function ToRows(Element, Columns: any): ({ any }?, string?)
	if type(Columns) ~= "table" then
		return nil, `a {typeof(Columns)} is not a table`
	end
	local Count = nil
	for _, Field in Element.Fields do
		local Column = Columns[Field.Name]
		if type(Column) ~= "table" then
			return nil, `column {Field.Name} is a {typeof(Column)}`
		end
		Count = Count or #Column
		if #Column ~= Count then
			return nil, `column {Field.Name} holds {#Column} items, not {Count}`
		end
	end
	local Items = table.create(Count)
	for Index = 1, Count do
		local Item = {}
		for _, Field in Element.Fields do
			Item[Field.Name] = Columns[Field.Name][Index]
		end
		Items[Index] = Item
	end
	return Items, nil
end

function Generate(Type)
	local Kind = Type.Kind
	if Kind == "array" and Type.Columns then
		return ToColumns(Type.Element, Generate(RowsOf(Type)))
	end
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
	elseif Kind == "unit" then
		return RandomDirection()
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
	elseif Kind == "array" and Type.Distinct then
		local Count = math.min(Length(Type.Min, Type.Max, 40, 400), KeySpace(Type.Element))
		local Items, Seen = {}, {}
		local Attempts = 0
		while #Items < Count and Attempts < Count * 50 do
			Attempts += 1
			local Item = GenerateKey(Type.Element)
			if not Seen[Item] then
				Seen[Item] = true
				table.insert(Items, Item)
			end
		end
		assert(#Items >= Type.Min, "could not find enough distinct items")
		if Type.Sorted then
			table.sort(Items)
		end
		return Items
	elseif Kind == "array" and Type.Sorted then
		local Count = Length(Type.Min, Type.Max, 40, 400)
		local Element = Type.Element
		local Items = table.create(Count)
		if Chance(0.3) then
			-- A dense run, whose small gaps take a low order.
			local At = Generate(Element)
			for Index = 1, Count do
				Items[Index] = At
				At = math.min(Element.Max, At + Between(0, 3))
			end
		else
			for Index = 1, Count do
				Items[Index] = Generate(Element)
			end
		end
		table.sort(Items)
		return Items
	elseif Kind == "array" then
		local Long = Type.Max == nil and TakesNoBits(Type.Element) and Chance(0.05)
		local Count = if Long then Between(1025, 1300) else Length(Type.Min, Type.Max, 40, 400)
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
		return RandomText(Length(Type.Min, Type.Max, 30, 3000))
	elseif Kind == "ascii" then
		return RandomAscii(Length(Type.Min, Type.Max, 30, 3000))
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

-- A Vector3's axes are f32, so an axis read back may also be off by its own rounding, half a
-- unit in its last place: a value half a step from two on the grid reads back a little past
-- half a step from what was sent.
local function CompareAxes(Type, Expected, Actual, Path: string): string?
	for _, Axis in { "X", "Y", "Z" } do
		local Rounding = math.abs(Actual[Axis]) * 2 ^ -24
		local Allowed = Type.Step * 0.5 + Rounding + 1e-9 * math.max(1, math.abs(Expected[Axis]))
		-- Written as `not <=` so a NaN is a mismatch.
		if not (math.abs(Expected[Axis] - Actual[Axis]) <= Allowed) then
			return Mismatch(`{Path}.{Axis}`, Expected[Axis], Actual[Axis])
		end
	end
	return nil
end

function Compare(Type, Expected: any, Actual: any, Path: string): string?
	local Kind = Type.Kind
	if Kind == "array" and Type.Columns then
		local Received, Problem = ToRows(Type.Element, Actual)
		if not Received then
			return `{Path}: received columns that are not a list: {Problem}`
		end
		return Compare(RowsOf(Type), assert(ToRows(Type.Element, Expected)), Received, Path)
	elseif Kind == "array" and Type.View then
		local Received, Problem = FromView(Type.Element, Actual)
		if not Received then
			return `{Path}: received a view that does not read back: {Problem}`
		end
		return Compare(RowsOf(Type), Expected, Received, Path)
	end
	if Kind == "optional" then
		if Expected == nil or Actual == nil then
			return if Expected == Actual then nil else Mismatch(Path, Expected, Actual)
		end
		return Compare(Type.Inner, Expected, Actual, Path)
	elseif Kind == "bool" or Kind == "int" or Kind == "enum" or Kind == "f64" or Kind == "string" or Kind == "ascii" then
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
	elseif Kind == "unit" then
		if Typeof(Actual) ~= "Vector3" or math.abs(Magnitude(Actual) - 1) > 1e-6 then
			return Mismatch(Path, Expected, Actual)
		end
		-- From the cross and dot products: `acos` of the dot alone turns the f32 rounding of a
		-- Vector3's length into hundredths of a degree.
		local E, A = Expected, Actual
		local Cross = Vector3.new(E.Y * A.Z - E.Z * A.Y, E.Z * A.X - E.X * A.Z, E.X * A.Y - E.Y * A.X)
		local Angle = math.deg(math.atan2(Magnitude(Cross), E.X * A.X + E.Y * A.Y + E.Z * A.Z))
		-- A Vector3 holds f32s, which move a direction by up to about 1e-5 degrees.
		if Angle > Type.Degrees + 1e-5 then
			return `{Path}: direction off by {Angle} degrees, more than the schema's {Type.Degrees}`
		end
		return nil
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
	if Kind == "array" and Type.Columns then
		local Items, Problem = ToRows(Type.Element, Value)
		if not Items then
			return Invalid(Path, Value, `not columns of one length: {Problem}`)
		end
		return Valid(RowsOf(Type), Items, Path, Strict)
	elseif Kind == "array" and Type.View then
		local Items, Problem = FromView(Type.Element, Value)
		if not Items then
			return Invalid(Path, Value, `not a view that reads back: {Problem}`)
		end
		return Valid(RowsOf(Type), Items, Path, Strict)
	end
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
	elseif Kind == "unit" then
		local Fits = Typeof(Value) == "Vector3" and math.abs(Magnitude(Value) - 1) <= 1e-6
		return if Fits then nil else Invalid(Path, Value, "not a direction of length 1")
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
	elseif Kind == "ascii" then
		local Fits = type(Value) == "string"
			and #Value >= Type.Min
			and (Type.Max == nil or #Value <= Type.Max)
			-- Every byte below 128 is a character of its own.
			and utf8.len(Value) == #Value
		return if Fits then nil else Invalid(Path, Value, `not ASCII of {Type.Min}..{Type.Max or "any"} characters`)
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

-- The events one side sends over one remote, and the codec's reader of that remote's frames.
type Channel = { FromClient: boolean, Reliable: boolean, Events: { any }, Reader: (...any) -> boolean }

local function NewChannel(FromClient: boolean, Reliable: boolean): Channel
	local Kind = if Reliable then "Reliable" else "Unreliable"
	local Reader = Codec[`Read{Kind}On{if FromClient then "Server" else "Client"}`]
	local Events = {}
	for _, Event in EVENTS do
		if Event.FromClient == FromClient and Event.Reliable == Reliable then
			table.insert(Events, Event)
		end
	end
	return { FromClient = FromClient, Reliable = Reliable, Events = Events, Reader = Reader }
end

local function Read(Channel: Channel, Frame: buffer, Instances: { any }?): boolean
	table.clear(Delivered)
	if Channel.FromClient then
		return Channel.Reader(Frame, SENDER, Instances)
	end
	return Channel.Reader(Frame, Instances)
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

-- Calls Writer as code using the codec would. Errors a writer raises for its sender must
-- blame the line of that call.
local function Send(Writer, ...)
	Writer(...)
end
local SEND_LINE = debug.info(Send, "l") + 1

-- Whether Problem is a Courier error that blames the line in Send.
local function BlamesSender(Problem: any): boolean
	return string.find(tostring(Problem), `:{SEND_LINE}: Courier: `, 1, true) ~= nil
end

local function Fail(Round: number, Problem: string)
	error(`{NAME}, seed {SEED}, round {Round}: {Problem}`, 0)
end

-- Sender is who a client's messages came from: SENDER unless given.
local function CheckDelivered(Round: number, Sent, Sender: any?)
	local From = Sender or SENDER
	if #Delivered ~= #Sent then
		Fail(Round, `sent {#Sent} messages, handlers received {#Delivered}`)
	end
	for Index, Message in Sent do
		local Received = Delivered[Index]
		if Received.Event ~= Message.Event then
			Fail(Round, `message {Index} was {Message.Event.Name}, read as {Received.Event.Name}`)
		end
		local Arguments, First = ReceivedFields(Received)
		if Message.Event.FromClient and Arguments[1] ~= From then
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

-- Sends a delta event twice on one stream, in two frames, the second with some fields as the
-- first had them, and fails unless each frame reads back whole and, when nothing changed, the
-- second is shorter: the test schemas' delta events each keep a field of a byte or more.
-- Where a client sends it and left a field out, a server holding nothing for the sender, one
-- new or one forgotten, must refuse the second frame. False if Event is not a delta event.
local OTHER_SENDER = { Name = "Other" }
local function CheckDelta(Round: number, Side, Event): boolean
	if not Event.Delta then
		return false
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local First, Second = {}, {}
	for Index, Field in Event.Fields do
		First[Index] = Generate(Field.Type)
		Second[Index] = if Chance(0.5) then Generate(Field.Type) else First[Index]
	end
	local LeftOut = false
	for Index, Field in Event.Fields do
		if Event.Kept[Field.Name] and First[Index] == Second[Index] then
			LeftOut = true
		end
	end
	local Lengths = {}
	for Step, Values in { First, Second } do
		Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
		local Frame, Instances = Codec.Finish(Stream)
		Lengths[Step] = buffer.len(Frame)
		if Step == 2 and LeftOut and Side.FromClient then
			table.clear(Delivered)
			if Side.Reader(Frame, OTHER_SENDER, Instances) or #Delivered > 0 then
				Fail(Round, `{Event.Name} took a delta from a sender it held nothing for`)
			end
		end
		local Worked, Accepted = pcall(Read, Side, Frame, Instances)
		if not (Worked and Accepted) then
			Fail(Round, `{Event.Name} refused its delta message {Step}: {Accepted}`)
		end
		CheckDelivered(Round, { { Event = Event, Values = Values } })
		if Step == 2 and LeftOut and Side.FromClient then
			Codec.Forget(SENDER)
			table.clear(Delivered)
			if Side.Reader(Frame, SENDER, Instances) or #Delivered > 0 then
				Fail(Round, `{Event.Name} took a delta from a sender it forgot`)
			end
		end
	end
	local Same = true
	for Index in Event.Fields do
		Same = Same and First[Index] == Second[Index]
	end
	if Same and Lengths[2] >= Lengths[1] then
		Fail(Round, `{Event.Name} sent {Lengths[2]} bytes unchanged, against {Lengths[1]} the first time`)
	end
	return true
end

-- Writes a delta event once to a scratch stream and appends it to two players' streams, as one
-- message sent to several players is, then reuses the scratch stream after Finish for a third
-- player. Each player's frames are read as their own sender, which stands for a receiver of its
-- own, and every frame must read back whole: neither the reused scratch stream nor the second
-- player's stream, which sent the event before the appended message, may leave out a field
-- against values its receiver no longer holds. False unless a client sends Event as a delta event.
local function CheckDeltaAppended(Round: number, Side, Event): boolean
	if not (Event.Delta and Side.FromClient) then
		return false
	end
	local function NewValues()
		local Values = {}
		for Index, Field in Event.Fields do
			Values[Index] = Generate(Field.Type)
		end
		return Values
	end
	local function WriteValues(Stream, Values)
		Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
	end
	-- Finishes Stream and reads its frame as Sender's, which must deliver Values.
	local function Deliver(Stream, Sender, Values, What: string)
		local Frame, Instances = Codec.Finish(Stream)
		table.clear(Delivered)
		local Worked, Accepted = pcall(Side.Reader, Frame, Sender, Instances)
		if not (Worked and Accepted) then
			Fail(Round, `{Event.Name} refused {What}: {Accepted}`)
		end
		CheckDelivered(Round, { { Event = Event, Values = Values } }, Sender)
	end

	local Own, Shared = NewValues(), NewValues()
	local Scratch = Codec.NewStream(STREAM_BYTES)
	local First, Second, Third =
		Codec.NewStream(STREAM_BYTES), Codec.NewStream(STREAM_BYTES), Codec.NewStream(STREAM_BYTES)
	local FirstSender, SecondSender, ThirdSender = { Name = "First" }, { Name = "Second" }, { Name = "Third" }

	WriteValues(Second, Own)
	Deliver(Second, SecondSender, Own, "the second player's own message")

	WriteValues(Scratch, Shared)
	Codec.Append(First, Scratch)
	Codec.Append(Second, Scratch)
	Codec.Finish(Scratch)
	Deliver(First, FirstSender, Shared, "the message appended to the first player")
	Deliver(Second, SecondSender, Shared, "the message appended to the second player")

	-- The second player's receiver now holds the appended values, not those its stream sent.
	WriteValues(Second, Own)
	Deliver(Second, SecondSender, Own, "the second player's message after the appended one")

	WriteValues(Scratch, Shared)
	Codec.Append(Third, Scratch)
	Codec.Finish(Scratch)
	Deliver(Third, ThirdSender, Shared, "a message appended from a reused scratch stream")

	for _, Sender in { FirstSender, SecondSender, ThirdSender } do
		Codec.Forget(Sender)
	end
	return true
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
	if Chance(0.3) then
		return table.move(Instances, 1, math.random(0, #Instances), 1, {})
	end
	local Copy = table.clone(Instances)
	for Index in Copy do
		if Chance(0.3) then
			Copy[Index] = Pick({ "text", 12, true, NewInstance("Folder"), InstanceHandle.new(NewInstance("Folder")) })
		end
	end
	return Copy
end

-- Reads a frame a client could send to Channel's remote, which fails unless the reader refuses
-- it or delivers only valid messages of Channel's own events. A remote no event goes over
-- accepts only the empty frame an empty stream makes.
local function CheckHostile(Round: number, Channel: Channel, Frame: buffer, Instances: { any }?)
	Shims.ResetLargestCreate()
	local Worked, Problem = pcall(Read, Channel, Frame, Instances)
	if not Worked then
		Fail(Round, `a reader raised an error on a damaged frame instead of refusing it: {Problem}`)
	end
	if Problem and #Channel.Events == 0 and buffer.len(Frame) > 0 then
		Fail(Round, `a remote no event goes over accepted a frame of {buffer.len(Frame)} bytes`)
	end
	local Holds = 8 * buffer.len(Frame) + #(Instances or {})
	local LargestCreate = Shims.LargestCreate()
	if LargestCreate > Holds then
		Fail(Round, `a damaged frame of {buffer.len(Frame)} bytes made a reader create a table of {LargestCreate}`)
	end
	for _, Message in Delivered do
		if Message.Event.Reliable ~= Channel.Reliable or Message.Event.FromClient ~= Channel.FromClient then
			local Remote = if Channel.Reliable then "reliable" else "unreliable"
			Fail(Round, `the {Remote} remote's reader delivered {Message.Event.Name}, which is not sent over it`)
		end
		local Arguments, First = ReceivedFields(Message)
		for FieldIndex, Field in Message.Event.Fields do
			local Path = `{Message.Event.Name}.{Field.Name}`
			local Invalid = Valid(Field.Type, Arguments[First + FieldIndex - 1], Path, Channel.FromClient)
			if Invalid then
				Fail(Round, `from a damaged frame, {Invalid}`)
			end
		end
	end
end

-- Values a writer must refuse

-- Whether a value of this type can hold a name the schema lacks: an enum, or a union's tag.
local function Spoilable(Type): boolean
	local Kind = Type.Kind
	if Kind == "enum" or Kind == "union" then
		return true
	elseif Kind == "struct" then
		for _, Field in Type.Fields do
			if Spoilable(Field.Type) then
				return true
			end
		end
		return false
	elseif Kind == "optional" then
		return Spoilable(Type.Inner)
	elseif Kind == "array" then
		return Spoilable(Type.Element)
	elseif Kind == "map" then
		return Spoilable(Type.Key) or Spoilable(Type.Value)
	end
	return false
end

-- The fields of Fields that can hold a name the schema lacks.
local function SpoilableFields(Fields)
	local Found = {}
	for _, Field in Fields do
		if Spoilable(Field.Type) then
			table.insert(Found, Field)
		end
	end
	return Found
end

-- A copy of Value with one enum value or union tag somewhere in it replaced by one the schema
-- lacks, and whether one was found: an empty array or map holds none.
local function Spoil(Type, Value): (boolean, any)
	local Kind = Type.Kind
	if Kind == "array" and Type.Columns then
		local Found, Spoiled = Spoil(RowsOf(Type), assert(ToRows(Type.Element, Value)))
		return Found, if Found then ToColumns(Type.Element, Spoiled) else nil
	end
	if Kind == "enum" then
		return true, Pick({ "NotAName", 1 })
	elseif Kind == "union" then
		local Copy = table.clone(Value)
		for _, Variant in Type.Variants do
			local Fields = SpoilableFields(Variant.Fields)
			if Variant.Name == Value.Kind and #Fields > 0 and Chance(0.5) then
				local Field = Pick(Fields)
				local Found, Spoiled = Spoil(Field.Type, Value[Field.Name])
				if Found then
					Copy[Field.Name] = Spoiled
					return true, Copy
				end
			end
		end
		Copy.Kind = "NotAVariant"
		return true, Copy
	elseif Kind == "struct" then
		local Field = Pick(SpoilableFields(Type.Fields))
		local Found, Spoiled = Spoil(Field.Type, Value[Field.Name])
		local Copy = table.clone(Value)
		Copy[Field.Name] = Spoiled
		return Found, Copy
	elseif Kind == "optional" then
		return Spoil(Type.Inner, if Value == nil then Generate(Type.Inner) else Value)
	elseif Kind == "array" then
		if #Value == 0 then
			return false, nil
		end
		local At = math.random(1, #Value)
		local Found, Spoiled = Spoil(Type.Element, Value[At])
		local Copy = table.clone(Value)
		Copy[At] = Spoiled
		return Found, Copy
	elseif Kind == "map" then
		local Key = next(Value)
		if Key == nil then
			return false, nil
		end
		local Copy = table.clone(Value)
		if Spoilable(Type.Key) and (not Spoilable(Type.Value) or Chance(0.5)) then
			local _, SpoiledKey = Spoil(Type.Key, Key)
			Copy[Key] = nil
			Copy[SpoiledKey] = Value[Key]
			return true, Copy
		end
		local Found, Spoiled = Spoil(Type.Value, Value[Key])
		Copy[Key] = Spoiled
		return Found, Copy
	end
	error(`{Kind} holds no names`)
end

-- Writes one message with a name its schema lacks, and fails unless the writer refuses it with
-- Courier's own error. False if the event had nowhere to put such a name this time.
local function CheckSpoiled(Round: number, Event): boolean
	local Fields = SpoilableFields(Event.Fields)
	if #Fields == 0 then
		return false
	end
	local Values = {}
	local Target = Pick(Fields)
	local Found, Spoiled = false, nil
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			Found, Spoiled = Spoil(Field.Type, Values[Index])
			Values[Index] = Spoiled
		end
	end
	if not Found then
		return false
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote {Show(Spoiled)} into {Target.Name} instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused a bad {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	return true
end

-- Whether a value of this type can hold a float a writer checks is finite: an f32, an f64 or
-- a real vector, outside a map's keys.
local function Poisonable(Type): boolean
	local Kind = Type.Kind
	if Kind == "f32" or Kind == "f64" or Kind == "realvector" then
		return true
	elseif Kind == "struct" then
		for _, Field in Type.Fields do
			if Poisonable(Field.Type) then
				return true
			end
		end
		return false
	elseif Kind == "union" then
		for _, Variant in Type.Variants do
			for _, Field in Variant.Fields do
				if Poisonable(Field.Type) then
					return true
				end
			end
		end
		return false
	elseif Kind == "optional" then
		return Poisonable(Type.Inner)
	elseif Kind == "array" then
		return Poisonable(Type.Element)
	elseif Kind == "map" then
		return Poisonable(Type.Value)
	end
	return false
end

local function PoisonableFields(Fields)
	local Found = {}
	for _, Field in Fields do
		if Poisonable(Field.Type) then
			table.insert(Found, Field)
		end
	end
	return Found
end

-- NaN, an infinity, or for a 32-bit float a double too large to be one.
local function BadFloat(Wide: boolean): number
	return Pick(if Wide then { 0 / 0, math.huge, -math.huge } else { 0 / 0, math.huge, -math.huge, 1e39 })
end

-- A copy of Value with one float somewhere in it replaced by Make(whether it is an f64),
-- whether one was found, the place a writer names it by after the field's own name, and the
-- vector axis if it was one: a list's vectors read whole are named without it.
local function Poison(Type, Value, Make: (boolean) -> number): (boolean, any, string, string?)
	local Kind = Type.Kind
	if Kind == "array" and Type.Columns then
		local Found, Poisoned, Place, Axis = Poison(RowsOf(Type), assert(ToRows(Type.Element, Value)), Make)
		return Found, if Found then ToColumns(Type.Element, Poisoned) else nil, Place, Axis
	end
	if Kind == "f32" or Kind == "f64" then
		return true, Make(Kind == "f64"), "", nil
	elseif Kind == "realvector" then
		local Axis = Pick({ "X", "Y", "Z" })
		local Axes = { X = Value.X, Y = Value.Y, Z = Value.Z }
		Axes[Axis] = Make(false)
		return true, Vector3.new(Axes.X, Axes.Y, Axes.Z), "", Axis
	elseif Kind == "struct" then
		local Field = Pick(PoisonableFields(Type.Fields))
		local Found, Poisoned, Place, Axis = Poison(Field.Type, Value[Field.Name], Make)
		local Copy = table.clone(Value)
		Copy[Field.Name] = Poisoned
		return Found, Copy, `.{Field.Name}{Place}`, Axis
	elseif Kind == "union" then
		local Variants = {}
		for _, Variant in Type.Variants do
			if #PoisonableFields(Variant.Fields) > 0 then
				table.insert(Variants, Variant)
			end
		end
		local Variant = Pick(Variants)
		local Fields = PoisonableFields(Variant.Fields)
		local Field = Pick(Fields)
		local Copy = GenerateFields(Variant.Fields, { Kind = Variant.Name })
		local Found, Poisoned, Place, Axis = Poison(Field.Type, Copy[Field.Name], Make)
		Copy[Field.Name] = Poisoned
		return Found, Copy, `.{Field.Name}{Place}`, Axis
	elseif Kind == "optional" then
		return Poison(Type.Inner, if Value == nil then Generate(Type.Inner) else Value, Make)
	elseif Kind == "array" then
		if #Value == 0 then
			return false, nil, "", nil
		end
		local At = math.random(1, #Value)
		local Found, Poisoned, Place, Axis = Poison(Type.Element, Value[At], Make)
		local Copy = table.clone(Value)
		Copy[At] = Poisoned
		return Found, Copy, `[]{Place}`, Axis
	elseif Kind == "map" then
		local Key = next(Value)
		if Key == nil then
			return false, nil, "", nil
		end
		local Found, Poisoned, Place, Axis = Poison(Type.Value, Value[Key], Make)
		local Copy = table.clone(Value)
		Copy[Key] = Poisoned
		return Found, Copy, `[value]{Place}`, Axis
	end
	error(`{Kind} holds no floats`)
end

-- Writes one message with a float that is NaN, infinite, or too large for an f32, and fails
-- unless the writer refuses it with Courier's own error naming that float and blaming the
-- sender. False if the event had nowhere to put one this time.
local function CheckPoisoned(Round: number, Event): boolean
	local Fields = PoisonableFields(Event.Fields)
	if #Fields == 0 then
		return false
	end
	local Values = {}
	local Target = Pick(Fields)
	local Found, Poisoned, Place, Axis = false, nil, "", nil
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			Found, Poisoned, Place, Axis = Poison(Field.Type, Values[Index], BadFloat)
			Values[Index] = Poisoned
		end
	end
	if not Found then
		return false
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote {Show(Poisoned)} into {Target.Name} instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused a bad {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	local Path = `{Event.Name}.{Target.Name}{Place}`
	local Named = string.find(Problem, `Courier: {Path}{if Axis then "." .. Axis else ""} must be a finite number`, 1, true)
		or Axis ~= nil and string.find(Problem, `Courier: {Path} must have finite components`, 1, true)
	if not Named then
		Fail(Round, `{Event.Name} refused a bad float at {Path}{if Axis then "." .. Axis else ""} naming another: {Problem}`)
	end
	return true
end

-- A float a reader must refuse once its exponent bits are all set. It is found in a frame by
-- its bits, which no other value is likely to share.
local MARKER = F32(1234.5678)

-- The marker's 32 bits as an f32, or the high word of its bits as an f64.
local function MarkerWord(Wide: boolean): number
	local Bits = buffer.create(8)
	if Wide then
		buffer.writef64(Bits, 0, MARKER)
		return buffer.readu32(Bits, 4)
	end
	buffer.writef32(Bits, 0, MARKER)
	return buffer.readu32(Bits, 0)
end

-- Each bit of Frame where Word's 32 bits start.
local function FindWord(Frame: buffer, Word: number): { number }
	local Found = {}
	local Bytes = buffer.len(Frame)
	for Byte = 0, Bytes - 4 do
		local Low = buffer.readu32(Frame, Byte)
		local High = if Byte + 4 < Bytes then buffer.readu8(Frame, Byte + 4) else 0
		for Shift = 0, 7 do
			if bit32.bor(bit32.rshift(Low, Shift), bit32.lshift(High, 32 - Shift)) == Word then
				table.insert(Found, Byte * 8 + Shift)
			end
		end
	end
	return Found
end

-- Writes one message with the marker in one of its floats, sets that float's exponent bits so
-- it reads as NaN or infinity, and fails unless the reader refuses the frame. False if the
-- event had nowhere to put the marker this time, or it was not alone in the frame.
local function CheckNonFiniteRead(Round: number, Channel: Channel, Event): boolean
	local Fields = PoisonableFields(Event.Fields)
	if #Fields == 0 then
		return false
	end
	local Values = {}
	local Target = Pick(Fields)
	local Found, Wide = false, false
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			Found, Values[Index] = Poison(Field.Type, Values[Index], function(IsWide: boolean): number
				Wide = IsWide
				return MARKER
			end)
		end
	end
	if not Found then
		return false
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
	local Frame, Instances = Codec.Finish(Stream)
	local At = FindWord(Frame, MarkerWord(Wide))
	if #At == 0 then
		Fail(Round, `{Event.Name}'s frame does not hold the float written into {Target.Name}`)
	elseif #At > 1 then
		return false
	end
	-- The exponent: bits 23 to 30 of an f32, 20 to 30 of an f64's high word.
	for Bit = if Wide then 20 else 23, 30 do
		local Position = At[1] + Bit
		local Byte = Position // 8
		buffer.writeu8(Frame, Byte, bit32.bor(buffer.readu8(Frame, Byte), bit32.lshift(1, Position % 8)))
	end
	local Worked, Accepted = pcall(Read, Channel, Frame, Instances)
	if not Worked then
		Fail(Round, `{Event.Name} raised an error on a non-finite {Target.Name}: {Accepted}`)
	end
	if Accepted or #Delivered > 0 then
		Fail(Round, `{Event.Name} accepted a non-finite float in {Target.Name}`)
	end
	return true
end

-- A server must refuse a client's string that is not UTF-8. Writes one of the event's own
-- strings as bytes that are not, and fails unless the server refuses the frame.
local function CheckBadText(Round: number, Channel: Channel, Event): boolean
	local Fields = {}
	for _, Field in Event.Fields do
		if Field.Type.Kind == "string" and (Field.Type.Max == nil or Field.Type.Max >= 1) then
			table.insert(Fields, Field)
		end
	end
	if not Channel.FromClient or #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			local Size = math.max(Field.Type.Min, 1)
			-- A lone continuation byte, then bytes no UTF-8 holds.
			Values[Index] = string.sub("\x80" .. string.rep("\xFF", Size), 1, Size)
		end
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
	local Frame, Instances = Codec.Finish(Stream)
	local Worked, Accepted = pcall(Read, Channel, Frame, Instances)
	if not Worked then
		Fail(Round, `{Event.Name} raised an error on a string that is not UTF-8: {Accepted}`)
	end
	if Accepted or #Delivered > 0 then
		Fail(Round, `{Event.Name} accepted a string that is not UTF-8 in {Target.Name}`)
	end
	return true
end

-- Writes a byte past ASCII into a top-level ascii field, and fails unless the writer refuses
-- it, naming the field and blaming the sender.
local function CheckNotAscii(Round: number, Event): boolean
	local Fields = {}
	for _, Field in Event.Fields do
		if Field.Type.Kind == "ascii" and (Field.Type.Max == nil or Field.Type.Max >= 1) then
			table.insert(Fields, Field)
		end
	end
	if #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			local Text = Values[Index]
			if #Text == 0 then
				Text = "a"
			end
			local At = math.random(1, #Text)
			Values[Index] = string.sub(Text, 1, At - 1) .. string.char(math.random(0x80, 0xFF)) .. string.sub(Text, At + 1)
		end
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote a byte past ASCII into {Target.Name} instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused a byte past ASCII in {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	if not string.find(Problem, `Courier: {Event.Name}.{Target.Name} must be ASCII`, 1, true) then
		Fail(Round, `{Event.Name} refused a byte past ASCII in {Target.Name} naming another: {Problem}`)
	end
	return true
end

-- Writes a top-level list held as columns with one column longer than the first, and fails
-- unless the writer refuses it, naming the list and blaming the sender.
local function CheckRagged(Round: number, Event): boolean
	local Fields = {}
	for _, Field in Event.Fields do
		local Type = Field.Type
		if Type.Kind == "array" and Type.Columns and #Type.Element.Fields >= 2 then
			table.insert(Fields, Field)
		end
	end
	if #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = Generate(Field.Type)
		if Field == Target then
			local Longer = Target.Type.Element.Fields[math.random(2, #Target.Type.Element.Fields)]
			table.insert(Values[Index][Longer.Name], Generate(Longer.Type))
		end
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote columns of {Target.Name} that differ in length instead of refusing them`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused ragged columns in {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	if not string.find(Problem, `Courier: {Event.Name}.{Target.Name} must hold its columns at one length`, 1, true) then
		Fail(Round, `{Event.Name} refused ragged columns in {Target.Name} naming another: {Problem}`)
	end
	return true
end

-- Writes a vector with no direction, zero or not finite, into a top-level unit field, and
-- fails unless the writer refuses it, naming the field and blaming the sender.
local function CheckNoDirection(Round: number, Event): boolean
	local Fields = {}
	for _, Field in Event.Fields do
		if Field.Type.Kind == "unit" then
			table.insert(Fields, Field)
		end
	end
	if #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = if Field == Target
			then Pick({ Vector3.new(0, 0, 0), Vector3.new(0 / 0, 1, 0), Vector3.new(1, math.huge, 0) })
			else Generate(Field.Type)
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote a vector with no direction into {Target.Name} instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused no direction in {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	if not string.find(Problem, `Courier: {Event.Name}.{Target.Name} must be a direction`, 1, true) then
		Fail(Round, `{Event.Name} refused no direction in {Target.Name} naming another: {Problem}`)
	end
	return true
end

-- The top-level lists of an event that hold at least two items and match Wanted.
local function OrderedLists(Event, Wanted: (any) -> boolean)
	local Found = {}
	for _, Field in Event.Fields do
		local Type = Field.Type
		if Type.Kind == "array" and (Type.Max == nil or Type.Max >= 2) and Wanted(Type) then
			table.insert(Found, Field)
		end
	end
	return Found
end

-- A list for Field of at least two items whose last two are out of order, or equal where the
-- list is distinct: each half of a sorted list's promise broken.
local function Disordered(Type)
	local Items
	repeat
		Items = Generate(Type)
	until #Items >= 2 and Items[1] ~= Items[2]
	local A, B = Items[1], Items[2]
	if A < B then
		A, B = B, A
	end
	if Type.Distinct and Chance(0.5) then
		A = B
	end
	Items[#Items - 1], Items[#Items] = A, B
	return Items
end

-- A list for a distinct list's Type of at least two items, whose last is its first again.
local function Repeated(Type)
	local Items
	repeat
		Items = Generate(Type)
	until #Items >= 3
	local Element = Type.Element
	local Ways = { "same" }
	if (Element.Kind == "string" or Element.Kind == "ascii") and Element.Max ~= nil then
		table.insert(Ways, "cut")
	elseif Element.Kind == "int" then
		table.insert(Ways, "range")
	end
	local Way = Pick(Ways)
	if Way == "cut" then
		-- Two strings alike up to the maximum the writer cuts them to.
		local Longest = string.rep("x", Element.Max)
		Items[#Items - 1], Items[#Items] = `{Longest}a`, `{Longest}b`
	elseif Way == "range" then
		-- Past the maximum, an int is clamped to it, or a sized int wraps round to the minimum.
		Items[#Items - 2], Items[#Items - 1], Items[#Items] = Element.Max, Element.Max + 1, Element.Min
	else
		Items[#Items] = Items[1]
	end
	return Items
end

-- Writes a distinct list with a repeat as its reader would see it, and fails unless the writer
-- refuses it, naming the list and blaming the sender.
local function CheckRepeatsWritten(Round: number, Event): boolean
	local Fields = OrderedLists(Event, function(Type)
		return Type.Distinct and not Type.Sorted
	end)
	if #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = if Field == Target then Repeated(Field.Type) else Generate(Field.Type)
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote a repeat in its distinct {Target.Name} instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused a repeat in {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	if not string.find(Problem, `Courier: {Event.Name}.{Target.Name} must hold no item twice`, 1, true) then
		Fail(Round, `{Event.Name} refused a repeat in {Target.Name} naming another: {Problem}`)
	end
	return true
end

-- A writer refuses a repeat, so a client's frame holds one only if it is hostile. Writes a
-- client's distinct list of strings, copies one item's bytes over another's in the frame, and
-- fails unless the server refuses the message.
local function CheckRepeats(Round: number, Channel: Channel, Event): boolean
	local Fields = OrderedLists(Event, function(Type)
		return Type.Distinct and not Type.Sorted and Type.Element.Kind == "string" and Type.Element.Max ~= nil
	end)
	if not Channel.FromClient or #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Length = Target.Type.Element.Max
	-- Bytes no other value of the frame is likely to hold, so each is found once.
	local First, Second = string.rep("", Length), string.rep("", Length)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = if Field == Target then { First, Second } else Generate(Field.Type)
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
	local Frame, Instances = Codec.Finish(Stream)
	local Text = buffer.tostring(Frame)
	local At = string.find(Text, Second, 1, true)
	if At == nil or string.find(Text, Second, At + 1, true) ~= nil or string.find(Text, First, 1, true) == nil then
		return false
	end
	buffer.writestring(Frame, At - 1, First)
	local Worked, Accepted = pcall(Read, Channel, Frame, Instances)
	if not Worked then
		Fail(Round, `{Event.Name} raised an error on a repeat in {Target.Name}: {Accepted}`)
	end
	if Accepted or #Delivered > 0 then
		Fail(Round, `{Event.Name} accepted a repeat in its distinct {Target.Name}`)
	end
	return true
end

-- Writes a sorted list out of order, and fails unless the writer refuses it, naming the list
-- and blaming the sender.
local function CheckUnsorted(Round: number, Event): boolean
	local Fields = OrderedLists(Event, function(Type)
		return Type.Sorted
	end)
	if #Fields == 0 then
		return false
	end
	local Target = Pick(Fields)
	local Values = {}
	for Index, Field in Event.Fields do
		Values[Index] = if Field == Target then Disordered(Field.Type) else Generate(Field.Type)
	end
	local Stream = Codec.NewStream(STREAM_BYTES)
	local Worked, Problem = pcall(Send, Codec.Write[Event.Name], Stream, table.unpack(Values, 1, #Event.Fields))
	if Worked then
		Fail(Round, `{Event.Name} wrote {Target.Name} out of order instead of refusing it`)
	end
	if not BlamesSender(Problem) then
		Fail(Round, `{Event.Name} refused an unsorted {Target.Name} without blaming the line that sent it: {Problem}`)
	end
	if not string.find(Problem, `Courier: {Event.Name}.{Target.Name} must be sorted`, 1, true) then
		Fail(Round, `{Event.Name} refused an unsorted {Target.Name} naming another: {Problem}`)
	end
	return true
end

-- Writes and appends messages to small streams until one cannot fit, and fails unless the
-- error blames the line that sent it. With Handler set, a full stream is emptied, so only a
-- message too big for an empty stream fails. How many writes failed.
local function CheckFull(Events, Handler: ((any) -> ())?): number
	Codec.SetOnFull(Handler :: any)
	local Failed = 0
	for _ = 1, 20 do
		local Stream = Codec.NewStream(math.random(16, 256))
		for _ = 1, 40 do
			local Event = Pick(Events)
			local Values = {}
			for Index, Field in Event.Fields do
				Values[Index] = Generate(Field.Type)
			end
			local Writer = Codec.Write[Event.Name]
			local Worked, Problem
			if Chance(0.2) then
				local From = Codec.NewStream(STREAM_BYTES)
				Writer(From, table.unpack(Values, 1, #Event.Fields))
				Worked, Problem = pcall(Send, Codec.Append, Stream, From)
			else
				Worked, Problem = pcall(Send, Writer, Stream, table.unpack(Values, 1, #Event.Fields))
			end
			if not Worked then
				if not BlamesSender(Problem) then
					Fail(0, `a stream too small for {Event.Name} raised an error that does not blame its sender: {Problem}`)
				end
				Failed += 1
				break
			end
		end
	end
	Codec.SetOnFull(nil :: any)
	return Failed
end

local Channels: { Channel } = {}
-- Each channel's twin: the same side's other remote.
local Twins: { [Channel]: Channel } = {}
-- Both remotes a client can send to, with events over them or not.
local ServerRemotes: { Channel } = {}
for _, FromClient in { false, true } do
	local Reliable, Unreliable = NewChannel(FromClient, true), NewChannel(FromClient, false)
	Twins[Reliable], Twins[Unreliable] = Unreliable, Reliable
	for _, Channel in { Reliable, Unreliable } do
		if #Channel.Events > 0 then
			table.insert(Channels, Channel)
		end
		if FromClient then
			table.insert(ServerRemotes, Channel)
		end
	end
end

local Messages, DamagedFrames, CrossedFrames, SpoiledWrites, PoisonedWrites, NonFiniteReads, BadTexts = 0, 0, 0, 0, 0, 0, 0
local NoDirections, Repeats, Unsorted, NotAscii, Ragged, Deltas, AppendedDeltas = 0, 0, 0, 0, 0, 0, 0
local RepeatsWritten = 0

-- Random bytes, which a client may send to a remote even when no event goes over it.
for _, Channel in ServerRemotes do
	local Empty = Codec.NewStream(64)
	if not Read(Channel, (Codec.Finish(Empty)), nil) then
		Fail(0, "a reader refused the frame of an empty stream")
	end
	for _ = 1, 50 do
		CheckHostile(0, Channel, buffer.fromstring(RandomBytes(math.random(0, 64))), nil)
		DamagedFrames += 1
	end
end

for Round = 1, ROUNDS do
	local Side = Pick(Channels)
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

	local Worked, Accepted = pcall(Read, Side, Frame, Instances)
	if not Worked then
		Fail(Round, `a reader raised an error on a good frame: {Accepted}`)
	end
	if not Accepted then
		Fail(Round, "a reader refused a good frame")
	end
	CheckDelivered(Round, Sent)
	Messages += #Sent

	if CheckSpoiled(Round, Pick(Side.Events)) then
		SpoiledWrites += 1
	end
	if CheckPoisoned(Round, Pick(Side.Events)) then
		PoisonedWrites += 1
	end
	if CheckNonFiniteRead(Round, Side, Pick(Side.Events)) then
		NonFiniteReads += 1
	end
	if CheckBadText(Round, Side, Pick(Side.Events)) then
		BadTexts += 1
	end
	if CheckNoDirection(Round, Pick(Side.Events)) then
		NoDirections += 1
	end
	if CheckRepeats(Round, Side, Pick(Side.Events)) then
		Repeats += 1
	end
	if CheckRepeatsWritten(Round, Pick(Side.Events)) then
		RepeatsWritten += 1
	end
	if CheckUnsorted(Round, Pick(Side.Events)) then
		Unsorted += 1
	end
	if CheckNotAscii(Round, Pick(Side.Events)) then
		NotAscii += 1
	end
	if CheckRagged(Round, Pick(Side.Events)) then
		Ragged += 1
	end
	if CheckDelta(Round, Side, Pick(Side.Events)) then
		Deltas += 1
	end
	if CheckDeltaAppended(Round, Side, Pick(Side.Events)) then
		AppendedDeltas += 1
	end

	-- Only the server defends itself: a client trusts what the server sends.
	-- A client may also send a frame to the remote its events do not go over.
	if Side.FromClient then
		for _ = 1, 10 do
			CheckHostile(Round, Side, Damage(Frame), DamageInstances(Instances))
			DamagedFrames += 1
		end
		CheckHostile(Round, Twins[Side], Frame, Instances)
		CrossedFrames += 1
	end
end

-- Each value a reader checks against the largest a writer stores is refused one above it: a
-- good message of the event, with that value's bits set to one more than its largest.
local function GetBits(Frame: buffer, Position: number, Bits: number): number
	local Value = 0
	for Bit = Bits - 1, 0, -1 do
		local At = Position + Bit
		Value = Value * 2 + bit32.extract(buffer.readu8(Frame, At // 8), At % 8, 1)
	end
	return Value
end
local function SetBits(Frame: buffer, Position: number, Bits: number, Value: number)
	for Bit = 0, Bits - 1 do
		local At = Position + Bit
		local Byte = buffer.readu8(Frame, At // 8)
		buffer.writeu8(Frame, At // 8, bit32.replace(Byte, math.floor(Value / 2 ^ Bit) % 2, At % 8, 1))
	end
end
local LimitsRefused = 0
for _, Channel in Channels do
	for _, Event in Channel.Events do
		for _, Limit in Event.Limits do
			local Stream = Codec.NewStream(STREAM_BYTES)
			Write(Stream, Event)
			local Frame, Instances = Codec.Finish(Stream)
			if GetBits(Frame, 0, Event.CodeBits) ~= Event.Code then
				Fail(0, `{Event.Name}'s message does not start its frame with its id`)
			end
			local Over = Limit.Max + 1
			SetBits(Frame, Limit.Position, Limit.Bits, Over)
			local Worked, Accepted = pcall(Read, Channel, Frame, Instances)
			if not Worked then
				Fail(0, `{Event.Name} raised an error on {Over} at bit {Limit.Position}: {Accepted}`)
			end
			if Accepted or #Delivered > 0 then
				Fail(0, `{Event.Name} accepted {Over} at bit {Limit.Position}, where {Limit.Max} is the largest`)
			end
			LimitsRefused += 1
		end
		-- Each item of a padded list of checked ints, in turn, one past the largest: a good
		-- message whose items are found by their bytes, with enough items to fill the loops
		-- that read four bytes at once and to leave some over.
		for _, Item in Event.Items do
			local Index = 0
			for At, Candidate in Event.Fields do
				if Candidate.Name == Item.Field then
					Index = At
				end
			end
			local Type = Event.Fields[Index].Type
			local Count = math.clamp(11, Type.Min, Type.Max or 11)
			local Values = {}
			for At, Other in Event.Fields do
				Values[At] = Generate(Other.Type)
			end
			local Items, Stored = table.create(Count), buffer.create(Count * Item.Bytes)
			for At = 1, Count do
				Items[At] = Between(Type.Element.Min, Type.Element.Max)
				local Number = Items[At] - Item.Min
				for Byte = 0, Item.Bytes - 1 do
					buffer.writeu8(Stored, (At - 1) * Item.Bytes + Byte, bit32.extract(Number, Byte * 8, 8))
				end
			end
			Values[Index] = Items
			local Stream = Codec.NewStream(STREAM_BYTES)
			Codec.Write[Event.Name](Stream, table.unpack(Values, 1, #Event.Fields))
			local Good, Instances = Codec.Finish(Stream)
			local Found = string.find(buffer.tostring(Good), buffer.tostring(Stored), 1, true)
			if Found == nil or string.find(buffer.tostring(Good), buffer.tostring(Stored), Found + 1, true) then
				Fail(0, `{Event.Name}'s {Item.Field} is not found once in its frame`)
			end
			for Over = 1, Count do
				local Frame = buffer.fromstring(buffer.tostring(Good))
				local At = Found - 1 + (Over - 1) * Item.Bytes
				for Byte = 0, Item.Bytes - 1 do
					buffer.writeu8(Frame, At + Byte, bit32.extract(Item.Max + 1, Byte * 8, 8))
				end
				local Worked, Accepted = pcall(Read, Channel, Frame, Instances)
				if not Worked then
					Fail(0, `{Event.Name} raised an error on {Item.Field}[{Over}] past its largest: {Accepted}`)
				end
				if Accepted or #Delivered > 0 then
					Fail(0, `{Event.Name} accepted {Item.Field}[{Over}] past its largest`)
				end
				LimitsRefused += 1
			end
		end
	end
end

local FullWrites = 0
-- Emptying an empty stream cannot make room, so the handler is never given one.
local EmptyStreamsHandled = 0
for _, Side in Channels do
	FullWrites += CheckFull(Side.Events, nil)
	FullWrites += CheckFull(Side.Events, function(Stream)
		if Codec.IsEmpty(Stream) then
			EmptyStreamsHandled += 1
		end
		Codec.Finish(Stream)
	end)
end
if EmptyStreamsHandled > 0 then
	Fail(0, `the full handler was given an empty stream {EmptyStreamsHandled} times`)
end

print(`ok {NAME}: {Messages} messages round tripped, {DamagedFrames} damaged frames read safely, {LimitsRefused} values over their largest refused, {CrossedFrames} frames sent to the other remote kept out, {SpoiledWrites} bad names refused, {PoisonedWrites} bad floats refused, {NonFiniteReads} non-finite floats refused, {BadTexts} strings not UTF-8 refused, {NoDirections} vectors with no direction refused, {Repeats} repeats refused, {RepeatsWritten} repeats refused by writers, {Unsorted} unsorted lists refused, {NotAscii} bytes past ASCII refused, {Ragged} ragged columns refused, {Deltas} deltas read back, {AppendedDeltas} appended deltas read back, {FullWrites} full streams blamed their senders`)
