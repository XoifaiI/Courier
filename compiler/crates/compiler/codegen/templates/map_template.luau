local function MapTemplate(Power: number): { [any]: any }
	return MAP_TEMPLATES[Power] or NewMapTemplate(Power)
end
