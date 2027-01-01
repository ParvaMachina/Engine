# The client's own texts. Message ids follow the keys the code and the UI definitions use.

## Numbers and dates
value-percent = { $value }%
date-long = { $day } { $month } { $year }
date-value = { $when }
calendar-month-1 = January
calendar-month-2 = February
calendar-month-3 = March
calendar-month-4 = April
calendar-month-5 = May
calendar-month-6 = June
calendar-month-7 = July
calendar-month-8 = August
calendar-month-9 = September
calendar-month-10 = October
calendar-month-11 = November
calendar-month-12 = December

## Top bar
hud-date = { $date }
hud-tick = Day { $tick }
hud-hash = Hash { $hash }
hud-playing = Playing { $name }
hud-save = Save
hud-load = Load
hud-language = Türkçe
hud-status = { $status }
speed-pause = Pause
speed-resume = Resume
mode-political = Political
mode-development = Development
mode-news = News age
mode-price = Price: { $good }
mode-population = Population
map-legend = { $legend }
legend-price = Price of { $good } on the map, as far as the news goes: brighter is dearer, the top is twice its base price or more; dark blue is unknown. Press the button again for the next good.
legend-population = People per province on the map, as far as the news goes: brighter is more, the top is { $top }k or more; dark blue is unknown.
news-legend = News age on the map: blue is current, yellow is { $days } days old or more, or unknown.
mode-debug = Debug: { $column }

## Map debug columns
column-owner = owner
column-kind = kind
column-development = development
column-population = population
column-besieger = besieger
column-siege_days = siege days

## Province panel
province-panel = Province
province-hint = Click a province on the map.
province-title = { $title }
province-line = { $kind ->
    [0] Land
    [1] Water
   *[2] Impassable
  } | development { $development } | population { $population ->
    [unknown] ?
   *[other] { $population }
  }
province-besieged = { $name ->
    [unknown] Siege: ?
   *[other] Besieged by { $name }
  }
province-owner = Owner: { $name }
nobody = nobody
country-treasury = Treasury { $value }
country-stability = Stability { $value }
country-war = At war: { $atWar }
tax-rate = Tax rate { $rate ->
    [unknown] ?
   *[other] { $rate }%
  }
tax-down = Tax -2%
tax-up = Tax +2%
tax-efficiency = Tax efficiency { $value ->
    [unknown] ?
   *[other] { $value } (hover for the sources)
  }
play-as = Play as { $name }

## Country table
countries-title = Countries
col-country = Country
col-news = News
col-treasury = Treasury
col-tax = Tax
col-stability = Stability
col-provinces = Prov.
col-war = War
war-yes = yes
war-no = no
news-now = now
news-days = { $days } d

## Side panels: the country table, the market, the population and the budget
plain-text = { $text }
tab-countries = Countries
tab-market = Market
tab-population = Population
tab-budget = Budget
population-thousands = { $value }k

## Market panel
market-title = Market of { $region }
market-none = No market here
market-news-now = Prices are current.
market-news-old = Prices are { $days } { $days ->
    [one] day
   *[other] days
  } old.
market-news-unknown = Prices: ?
market-note = Supply and demand: the last quarterly turn. Hover a row to see why its price is what it is.
market-note-abroad = Supply, demand and what makes a price are known only of your own markets.
col-good = Good
col-price = Price
col-supply = Supply
col-demand = Demand
region-alps = the Alps
region-balkans = the Balkans
region-central_europe = Central Europe
region-east = the East
region-france = France
region-germany = Germany
region-iberia = Iberia
region-isles = the Isles
region-italy = Italy
region-low_countries = the Low Countries
region-north = the North

## Population panel
population-title = { $country }: { $people }
population-work = At work: { $work }k, { $share } of the people
population-work-unknown = At work: ?
col-province = Province
col-people = People
col-at-work = Work
col-class = Class
col-needs = Needs
col-wealth = Gold
population-note = Needs: the share met in the last quarterly turn.

## Budget panel
budget-title = { $country }
budget-note = Tax comes in when a market takes its quarterly turn. Spending and upkeep go out every month.
budget-lines-title = Income and expenses
col-this-month = This month
col-last-month = Last month
budget-line-opening = Opening
budget-line-tax = Tax
budget-line-upkeep = Upkeep
budget-line-spending = Spending
budget-line-construction = Construction
budget-line-event = Events
col-item = Item
col-value = Value
budget-treasury = Treasury
budget-tax-rate = Tax rate
budget-efficiency = Tax efficiency
budget-stability = Stability
budget-army = Army strength
budget-war = At war
budget-provinces = Provinces

## Price tooltip: the items of `explain --why` on a price
price-tooltip-title = Price of { $good }
price-tooltip-body = { $value } now; { $previous } before the last turn of the market.
price-tooltip-base = Base price: { $value }
price-tooltip-inactive = { $name }: inactive
price-stage-flat = Flat: base plus flat sources = { $value }
price-stage-change = Changes: times { $factor } = { $value }
price-tooltip-change = { $name }: { $amount } (change)
price-tooltip-target = Target: { $value }
price-tooltip-share = Share of the way to the target: { $value }
price-tooltip-result = Price: { $value }
price-tooltip-unknown = What makes the price in another market is not news: ?

## News: what is shown of another country is as old as it takes to reach the capital
value-number = { $value }
value-aged = { $value } (~{ $days } { $days ->
    [one] day
   *[other] days
  } ago)

## Tooltips
why-not = Why not
tooltip-tax-title = Tax efficiency
tooltip-tax-body = Base { $base } plus what the sources below add: { $total } in all.
tooltip-line = { $name }: { $amount }
tooltip-line-increase = { $name }: { $amount } (increase)
tooltip-line-multiply = { $name }: x{ $amount } (multiplier)
tooltip-line-inactive = { $name }: inactive (would be { $amount })
tooltip-line-inactive-increase = { $name }: inactive (would be { $amount }, increase)
tooltip-line-inactive-multiply = { $name }: inactive (would be x{ $amount })
tooltip-stage-flat = Flat: base plus flat sources = { $value }
tooltip-stage-increase = Increases: times { $factor } = { $value }
tooltip-stage-multiply = Multipliers: = { $value }
tooltip-stage-capped = Held within the limits: { $value }
rule-line = { $expr }: { $value }
rule-yes = yes
rule-no = no
rule-and = and
rule-or = or
rule-not = not
rule-negated = not { $what }
rule-actor-stability = Stability
rule-actor-treasury = Treasury
rule-actor-tax_rate = Tax rate
rule-actor-at_war = At war
rule-actor-capital-development = Capital development
rule-actor-capital-population = Capital population
rule-market_good-supply = Supply
rule-market_good-demand = Demand
rule-market_good-traded = Traded
rule-market_good-good = Good
rule-market_good-market = Market
tooltip-condition = Condition
tooltip-amount = Amount

## Event window
event-deadline = Answer by { $date }, or "{ $option }" is taken.
event-held = The game is paused for this; it goes on when you answer.

## Notifications
notice-fired = { $date }: { $event } ({ $country })
notice-choice = { $date }: { $event } needs your answer
notice-resolved = { $date }: { $event } - { $option }
notice-dropped = An event chain was cut short: { $event }
notice-saved = Saved day { $tick } (hash { $hash }) to { $path }
notice-loaded = Loaded day { $tick } (hash { $hash }) from { $path }
notice-save-failed = Save failed: { $reason }
notice-load-failed = Load failed: { $reason }
notice-content-changed = { $count ->
    [0] The save was made with other content and was loaded with it.
    [one] The save was made with other content and was brought up to date (1 change).
   *[other] The save was made with other content and was brought up to date ({ $count } changes).
}
notice-options-forgotten = Options that no longer exist were forgotten from past events: { $options }
notice-swap = Content reloaded.
notice-swap-recovered = The content loads again; the game runs it as it was.
notice-ui-recovered = The UI definition loads again.
notice-l10n-recovered = The translations load again.
notice-swap-restart = A definition or an event option was added, removed or reordered ({ $kinds }): restart the game to apply it (swap.needs_restart).
notice-swap-failed = The content could not be reloaded: { $reason }
notice-ui-failed = The UI definition could not be reloaded: { $reason }
notice-l10n-failed = The translations could not be reloaded: { $reason }
notice-choice-failed = The choice was refused: { $reason }
save-failed-busy = orders are still waiting; try again in a moment
save-failed-orders = the simulation failed while applying orders: { $error }
failure-with-more = { $first } (and { $count } more; see the log)

## Status line
status-event-paused = Paused: { $event } needs your answer
status-tax-queued = Tax of { $name } set to { $rate } (applies at the next tick)
status-no-player = There is no country to act for
status-select-owner = Select a province that has an owner first
status-queue-full = The command queue is full
status-speed-failed = The speed could not be changed: { $reason }
status-devtools-stopped = Developer tools stopped: { $reason }
status-simulation-halted = The simulation stopped after an error and takes no more orders
status-simulation-closed = The game is shutting down and takes no more orders
status-unknown-order = The game has no order of this kind: { $kind }

## Refusals (the keys of the simulation's denials)
command-not_your_country = You can only give orders for your own country
command-not_your_army = That army is not yours
command-not_your_province = That province is not yours
command-no_issuer = The command has no issuer
tax-unknown_country = There is no such country
tax-out_of_range = The tax rate must stay between 0% and { $max }
war-unknown_country = There is no such country
war-self = A country cannot declare war on itself
war-already_at_war = The country is already at war
war-target_at_war = The target is already at war
war-truce = A truce with { $who } holds until { $until }
war-cannot_schedule_peace = Peace could not be scheduled
war-cannot_record_opinion = The opinion could not be recorded
move-unknown_army = There is no such army
move-not_land = An army can only move to land
move-already_there = The army is already there
move-no_route = There is no route there
build-not_land = Only land can be built on
build-unowned = Nobody owns that province
build-no_funds = Building costs { $cost }
build-fully_developed = The province is fully developed
build-already_building = Something is already being built there
build-cooldown = Building there again is possible after { $until }
build-cannot_start = Construction could not start
invest-unknown_workplace = There is no such workplace
invest-unowned = Nobody owns that workplace
invest-no_funds = Investing costs { $cost }
invest-fully_grown = The workplace cannot grow further
invest-already_investing = An investment is already under way there
invest-cooldown = Investing there again is possible after { $until }
invest-cannot_start = The investment could not start
controller-unknown_country = There is no such country
choice-unavailable = There is nothing to choose
choice-unknown = That choice no longer waits for an answer
choice-not_owner = That choice is not yours
choice-option_unavailable = That option cannot be taken now
choice-cannot_resolve = The choice could not be applied
sandbox-table_unavailable = The world is missing a table
sandbox-resource_unavailable = The world is missing its content

## Tooltip
tooltip-unlocked = click to lock
tooltip-locked = locked - Esc closes
