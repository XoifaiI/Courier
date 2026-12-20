local function UnpackRotation(
	PX: number,
	PY: number,
	PZ: number,
	DroppedIndex: number,
	A: number,
	B: number,
	C: number,
	Scale: number
): CFrame
	local P, Q, R = A * Scale - HALF_SQRT2, B * Scale - HALF_SQRT2, C * Scale - HALF_SQRT2
	local Dropped = math.sqrt(math.max(0, 1 - P * P - Q * Q - R * R))
	if DroppedIndex == 0 then
		return CFrame.new(PX, PY, PZ, Dropped, P, Q, R)
	elseif DroppedIndex == 1 then
		return CFrame.new(PX, PY, PZ, P, Dropped, Q, R)
	elseif DroppedIndex == 2 then
		return CFrame.new(PX, PY, PZ, P, Q, Dropped, R)
	end
	return CFrame.new(PX, PY, PZ, P, Q, R, Dropped)
end
