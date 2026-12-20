local function PackCFrame(Value: CFrame, Steps: number): (number, number, number, number, number, number, number)
	local PX, PY, PZ, R00, R01, R02, R10, R11, R12, R20, R21, R22 = Value:GetComponents()
	local X, Y, Z, W
	local Trace = R00 + R11 + R22
	if Trace > 0 then
		local S = math.sqrt(Trace + 1)
		local InvS = 0.5 / S
		W, X, Y, Z = 0.5 * S, (R21 - R12) * InvS, (R02 - R20) * InvS, (R10 - R01) * InvS
	elseif R00 > R11 and R00 > R22 then
		local S = math.sqrt(1 + R00 - R11 - R22)
		local InvS = 0.5 / S
		W, X, Y, Z = (R21 - R12) * InvS, 0.5 * S, (R01 + R10) * InvS, (R02 + R20) * InvS
	elseif R11 > R22 then
		local S = math.sqrt(1 + R11 - R00 - R22)
		local InvS = 0.5 / S
		W, X, Y, Z = (R02 - R20) * InvS, (R01 + R10) * InvS, 0.5 * S, (R12 + R21) * InvS
	else
		local S = math.sqrt(1 + R22 - R00 - R11)
		local InvS = 0.5 / S
		W, X, Y, Z = (R10 - R01) * InvS, (R02 + R20) * InvS, (R12 + R21) * InvS, 0.5 * S
	end
	local LargestIndex, A, B, C, Largest, AbsL = 0, Y, Z, W, X, math.abs(X)
	local AbsY = math.abs(Y)
	if AbsY > AbsL then
		LargestIndex, A, B, C, Largest, AbsL = 1, X, Z, W, Y, AbsY
	end
	local AbsZ = math.abs(Z)
	if AbsZ > AbsL then
		LargestIndex, A, B, C, Largest, AbsL = 2, X, Y, W, Z, AbsZ
	end
	if math.abs(W) > AbsL then
		LargestIndex, A, B, C, Largest = 3, X, Y, Z, W
	end
	local Scale = if Largest < 0 then -Steps * HALF_SQRT2 else Steps * HALF_SQRT2
	local Offset = Steps * 0.5 + 0.5
	return PX,
		PY,
		PZ,
		LargestIndex,
		math.floor(math.min(math.max(0, A * Scale + Offset), Steps)),
		math.floor(math.min(math.max(0, B * Scale + Offset), Steps)),
		math.floor(math.min(math.max(0, C * Scale + Offset), Steps))
end
