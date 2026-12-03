--!nocheck
-- Stand-ins for what luau.exe lacks and Roblox has: Vector3, CFrame (position and quaternion),
-- InstanceHandle, fake instances, typeof that knows them, and the vector buffer functions. It
-- also counts table.create, so the harness can check a damaged frame never makes a reader
-- allocate more than the frame could hold. Required by the harness and, through the globals
-- round_trip.rs assigns at its top, by the generated module.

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

-- Roblox keeps a Vector3's components as f32s, so one too large for an f32 is infinite.
local Single = buffer.create(4)
local function F32(Value: number): number
	buffer.writef32(Single, 0, Value)
	return buffer.readf32(Single, 0)
end

function Vector3.new(X: number?, Y: number?, Z: number?)
	return setmetatable({ X = F32(X or 0), Y = F32(Y or 0), Z = F32(Z or 0) }, VectorMeta)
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

local function ReadVector(Source: buffer, Offset: number)
	return Vector3.new(buffer.readf32(Source, Offset), buffer.readf32(Source, Offset + 4), buffer.readf32(Source, Offset + 8))
end

local function WriteVector(Target: buffer, Offset: number, Value)
	buffer.writef32(Target, Offset, Value.X)
	buffer.writef32(Target, Offset + 4, Value.Y)
	buffer.writef32(Target, Offset + 8, Value.Z)
end

-- The largest table the module has created since this was last reset: a reader must not let
-- a frame make it allocate more than the frame could hold.
local LargestCreate = 0

local function CreateTable(Count: number, Value: any)
	LargestCreate = math.max(LargestCreate, Count)
	return table.create(Count, Value)
end

return {
	Vector3 = Vector3,
	CFrame = CFrame,
	InstanceHandle = InstanceHandle,
	Typeof = Typeof,
	NewInstance = NewInstance,
	-- The names the generated module reads as globals, in the order round_trip.rs assigns them.
	Globals = function()
		return Vector3, CFrame, InstanceHandle, Typeof, ReadVector, WriteVector, CreateTable
	end,
	ResetLargestCreate = function()
		LargestCreate = 0
	end,
	LargestCreate = function(): number
		return LargestCreate
	end,
}
