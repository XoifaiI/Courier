local function UnpackUnit(A: number, B: number, Half: number): Vector3
	-- Divided rather than scaled, so the middle step is 0 and the last 1 exactly.
	local X, Y = (A - Half) / Half, (B - Half) / Half
	local Z = 1 - math.abs(X) - math.abs(Y)
	if Z < 0 then
		X, Y = (1 - math.abs(Y)) * (if X >= 0 then 1 else -1), (1 - math.abs(X)) * (if Y >= 0 then 1 else -1)
	end
	local Inverse = 1 / math.sqrt(X * X + Y * Y + Z * Z)
	return Vector3.new(X * Inverse, Y * Inverse, Z * Inverse)
end
