local function UnpackRotation(Index: number, A: number, B: number, C: number, Steps: number): (number, number, number, number)
	local Scale = SQRT2 / Steps
	local P, Q, R = A * Scale - HALF_SQRT2, B * Scale - HALF_SQRT2, C * Scale - HALF_SQRT2
	local D = math.sqrt(math.max(0, 1 - P * P - Q * Q - R * R))
	if Index == 0 then
		return D, P, Q, R
	elseif Index == 1 then
		return P, D, Q, R
	elseif Index == 2 then
		return P, Q, D, R
	end
	return P, Q, R, D
end
