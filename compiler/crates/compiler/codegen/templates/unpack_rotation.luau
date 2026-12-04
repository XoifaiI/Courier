local function UnpackRotation(
	DroppedIndex: number,
	A: number,
	B: number,
	C: number,
	Steps: number
): (number, number, number, number)
	local Scale = SQRT2 / Steps
	local P, Q, R = A * Scale - HALF_SQRT2, B * Scale - HALF_SQRT2, C * Scale - HALF_SQRT2
	local Dropped = math.sqrt(math.max(0, 1 - P * P - Q * Q - R * R))
	if DroppedIndex == 0 then
		return Dropped, P, Q, R
	elseif DroppedIndex == 1 then
		return P, Dropped, Q, R
	elseif DroppedIndex == 2 then
		return P, Q, Dropped, R
	end
	return P, Q, R, Dropped
end
