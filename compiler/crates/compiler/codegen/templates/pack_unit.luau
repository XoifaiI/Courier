local function PackUnit(Value: Vector3, Half: number): (number, number)
	local X, Y, Z = Value.X, Value.Y, Value.Z
	local AbsX, AbsY = math.abs(X), math.abs(Y)
	local Length = AbsX + AbsY + math.abs(Z)
	if not (Length > 0 and Length < math.huge) then
		return 0 / 0, 0
	end
	local Inv = Half / Length
	if Z < 0 then
		local NY = Half - AbsY * Inv
		local NX = Half - AbsX * Inv
		X = if X >= 0 then NY else -NY
		Y = if Y >= 0 then NX else -NX
	else
		X *= Inv
		Y *= Inv
	end
	local Offset = Half + 0.5
	return math.floor(X + Offset), math.floor(Y + Offset)
end
