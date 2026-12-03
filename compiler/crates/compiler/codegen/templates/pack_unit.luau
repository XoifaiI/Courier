local function PackUnit(Value: Vector3, Half: number): (number, number)
	-- The direction's point on the octahedron |x| + |y| + |z| = 1, its lower half folded out
	-- over the upper half's corners, so that two coordinates in -1..1 name it.
	local X, Y, Z = Value.X, Value.Y, Value.Z
	local Length = math.abs(X) + math.abs(Y) + math.abs(Z)
	if not (Length > 0 and Length < math.huge) then
		-- No direction: zero, NaN or infinite. The caller refuses the NaN.
		return 0 / 0, 0
	end
	X, Y = X / Length, Y / Length
	if Z < 0 then
		X, Y = (1 - math.abs(Y)) * (if X >= 0 then 1 else -1), (1 - math.abs(X)) * (if Y >= 0 then 1 else -1)
	end
	return math.round((X + 1) * Half), math.round((Y + 1) * Half)
end
