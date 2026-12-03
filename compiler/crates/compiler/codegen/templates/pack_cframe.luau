local function PackCFrame(Value: CFrame, Steps: number): (number, number, number, number, number, number, number)
	-- Untyped: Roblox's native code already knows these are numbers. Typed locals ran no faster
	-- there (77 ns a call either way), and typed parameters of a helper took longer.
	local PX, PY, PZ, R00, R01, R02, R10, R11, R12, R20, R21, R22 = Value:GetComponents()
	local X, Y, Z, W
	local Trace = R00 + R11 + R22
	if Trace > 0 then
		local S = math.sqrt(Trace + 1) * 2
		W, X, Y, Z = 0.25 * S, (R21 - R12) / S, (R02 - R20) / S, (R10 - R01) / S
	elseif R00 > R11 and R00 > R22 then
		local S = math.sqrt(1 + R00 - R11 - R22) * 2
		W, X, Y, Z = (R21 - R12) / S, 0.25 * S, (R01 + R10) / S, (R02 + R20) / S
	elseif R11 > R22 then
		local S = math.sqrt(1 + R11 - R00 - R22) * 2
		W, X, Y, Z = (R02 - R20) / S, (R01 + R10) / S, 0.25 * S, (R12 + R21) / S
	else
		local S = math.sqrt(1 + R22 - R00 - R11) * 2
		W, X, Y, Z = (R10 - R01) / S, (R02 + R20) / S, (R12 + R21) / S, 0.25 * S
	end
	local Index, A, B, C, Largest = 0, Y, Z, W, X
	if math.abs(Y) > math.abs(Largest) then
		Index, A, B, C, Largest = 1, X, Z, W, Y
	end
	if math.abs(Z) > math.abs(Largest) then
		Index, A, B, C, Largest = 2, X, Y, W, Z
	end
	if math.abs(W) > math.abs(Largest) then
		Index, A, B, C, Largest = 3, X, Y, Z, W
	end
	local Scale = if Largest < 0 then -Steps / SQRT2 else Steps / SQRT2
	local Offset = Steps * 0.5
	return PX,
		PY,
		PZ,
		Index,
		math.round(math.min(math.max(0, A * Scale + Offset), Steps)),
		math.round(math.min(math.max(0, B * Scale + Offset), Steps)),
		math.round(math.min(math.max(0, C * Scale + Offset), Steps))
end
