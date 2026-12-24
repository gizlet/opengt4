//! Pure-Rust GT Mode career simulation: credits, day clock, multi-car garage,
//! dealership, rotating used car lot, maintenance (wash/oil/chassis/wing),
//! aftermarket tuning & setup, event eligibility/prizes, licenses, and missions.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use opengt4_formats::specdb::{
    CarSpecRecord, LicenseFinish, LicenseTestRecord, RaceEventRecord, SpecDatabase, SpecPartInfo,
};

use crate::physics::{TireCompound, TuningSetup};

pub const STARTING_CREDITS: u64 = 10_000;
pub const WASH_PRICE_CR: u64 = 50;
pub const OIL_PRICE_CR: u64 = 50;
pub const CHASSIS_PRICE_CR: u64 = 50_000;
pub const WING_PRICE_CR: u64 = 1_200;
pub const REPAINT_PRICE_CR: u64 = 500;
pub const PART_COUNT: usize = 14;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PartSlot {
    Turbo = 0,
    Supercharger = 1,
    NaTune = 2,
    Muffler = 3,
    Computer = 4,
    Intercooler = 5,
    PortPolish = 6,
    EngineBalance = 7,
    Displacement = 8,
    Lightweight = 9,
    Brake = 10,
    Suspension = 11,
    Lsd = 12,
    Nos = 13,
}

impl PartSlot {
    pub const ALL: [Self; PART_COUNT] = [
        Self::Turbo,
        Self::Supercharger,
        Self::NaTune,
        Self::Muffler,
        Self::Computer,
        Self::Intercooler,
        Self::PortPolish,
        Self::EngineBalance,
        Self::Displacement,
        Self::Lightweight,
        Self::Brake,
        Self::Suspension,
        Self::Lsd,
        Self::Nos,
    ];

    pub fn from_index(i: usize) -> Option<Self> {
        Self::ALL.get(i).copied()
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Turbo, false) => "TURBO KIT",
            (Self::Turbo, true) => "涡轮增压",
            (Self::Supercharger, false) => "SUPERCHARGER",
            (Self::Supercharger, true) => "机械增压",
            (Self::NaTune, false) => "NA TUNE",
            (Self::NaTune, true) => "自吸强化",
            (Self::Muffler, false) => "EXHAUST",
            (Self::Muffler, true) => "排气系统",
            (Self::Computer, false) => "RACING ECU",
            (Self::Computer, true) => "竞技 ECU",
            (Self::Intercooler, false) => "INTERCOOLER",
            (Self::Intercooler, true) => "中冷器",
            (Self::PortPolish, false) => "PORT POLISH",
            (Self::PortPolish, true) => "气道抛光",
            (Self::EngineBalance, false) => "ENG BALANCE",
            (Self::EngineBalance, true) => "引擎动平衡",
            (Self::Displacement, false) => "DISPLACEMENT",
            (Self::Displacement, true) => "扩缸套件",
            (Self::Lightweight, false) => "WEIGHT REDUCE",
            (Self::Lightweight, true) => "车身轻量化",
            (Self::Brake, false) => "RACING BRAKE",
            (Self::Brake, true) => "竞技刹车",
            (Self::Suspension, false) => "SUSPENSION",
            (Self::Suspension, true) => "竞技悬挂",
            (Self::Lsd, false) => "LSD DIFF",
            (Self::Lsd, true) => "限滑差速器",
            (Self::Nos, false) => "NITROUS (NOS)",
            (Self::Nos, true) => "氮气加速",
        }
    }

    pub fn max_stage(self) -> u8 {
        match self {
            Self::Turbo => 4,
            Self::NaTune | Self::Muffler | Self::Lightweight | Self::Suspension | Self::Lsd => 3,
            Self::Intercooler => 2,
            _ => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartOffer {
    pub slot: PartSlot,
    pub stage: u8,
    pub price_cr: u64,
    pub power_mul: u16, // percent (100 = 1.0x)
    pub mass_pct: u8,   // percent (100 = 1.0x)
    pub from_db: bool,
}

pub fn tire_price_cr(compound: TireCompound) -> u64 {
    match compound {
        TireCompound::Comfort => 1_800,
        TireCompound::SportsHard => 3_200,
        TireCompound::SportsMedium => 0, // factory default
        TireCompound::SportsSoft => 5_500,
        TireCompound::RacingHard => 9_500,
        TireCompound::RacingMedium => 16_000,
        TireCompound::RacingSoft => 26_000,
        TireCompound::Dirt => 4_500,
        TireCompound::Snow => 4_500,
    }
}

/// Resolve price and effect for `(slot, stage)`, preferring decoded `SpecDB` rows.
pub fn resolve_part_offer(
    slot: PartSlot,
    stage: u8,
    db_parts: Option<&[SpecPartInfo]>,
) -> PartOffer {
    let si = slot as u8;
    if let Some(list) = db_parts {
        if let Some(hit) = list.iter().find(|p| p.slot == si && p.stage == stage) {
            let fallback = default_part_offer(slot, stage);
            return PartOffer {
                slot,
                stage,
                price_cr: if hit.price_cr > 0 {
                    u64::from(hit.price_cr)
                } else {
                    fallback.price_cr
                },
                power_mul: if hit.power_pct > 100 {
                    hit.power_pct.clamp(101, 220)
                } else {
                    fallback.power_mul
                },
                mass_pct: if hit.mass_pct > 0 && hit.mass_pct < 100 {
                    hit.mass_pct.clamp(78, 99)
                } else {
                    fallback.mass_pct
                },
                from_db: true,
            };
        }
    }
    default_part_offer(slot, stage)
}

fn default_part_offer(slot: PartSlot, stage: u8) -> PartOffer {
    let (price, pwr, mass) = match (slot, stage) {
        (PartSlot::Turbo, 1) => (4_500, 118, 100),
        (PartSlot::Turbo, 2) => (12_500, 136, 100),
        (PartSlot::Turbo, 3) => (38_000, 158, 100),
        (PartSlot::Turbo, _) => (78_000, 182, 100),
        (PartSlot::Supercharger, _) => (13_500, 128, 100),
        (PartSlot::NaTune, 1) => (4_800, 110, 100),
        (PartSlot::NaTune, 2) => (12_000, 124, 100),
        (PartSlot::NaTune, _) => (42_000, 142, 100),
        (PartSlot::Muffler, 1) => (1_500, 103, 100),
        (PartSlot::Muffler, 2) => (2_800, 106, 100),
        (PartSlot::Muffler, _) => (4_600, 109, 100),
        (PartSlot::Computer, _) => (1_200, 105, 100),
        (PartSlot::Intercooler, 1) => (1_800, 105, 100),
        (PartSlot::Intercooler, _) => (3_000, 109, 100),
        (PartSlot::PortPolish, _) => (5_200, 105, 100),
        (PartSlot::EngineBalance, _) => (11_000, 104, 100),
        (PartSlot::Displacement, _) => (8_500, 108, 100),
        (PartSlot::Lightweight, 1) => (1_200, 100, 93),
        (PartSlot::Lightweight, 2) => (5_200, 100, 88),
        (PartSlot::Lightweight, _) => (21_000, 100, 83),
        (PartSlot::Brake, _) => (4_500, 100, 100),
        (PartSlot::Suspension, 1) => (3_000, 100, 100),
        (PartSlot::Suspension, 2) => (7_200, 100, 100),
        (PartSlot::Suspension, _) => (15_500, 100, 100),
        (PartSlot::Lsd, 1) => (1_800, 100, 100),
        (PartSlot::Lsd, 2) => (4_200, 100, 100),
        (PartSlot::Lsd, _) => (6_400, 100, 100),
        (PartSlot::Nos, _) => (5_000, 100, 100),
    };
    PartOffer {
        slot,
        stage,
        price_cr: price,
        power_mul: pwr,
        mass_pct: mass,
        from_db: false,
    }
}

/// Deterministic catalog price for any car (handles `0`-price prize/concept entries).
pub fn dealership_price_cr(rec: Option<&CarSpecRecord>) -> u64 {
    let Some(r) = rec else {
        return 18_000;
    };
    if r.price_cr > 0 {
        return u64::from(r.price_cr);
    }
    let ps = u64::from(r.peak_ps.max(80));
    (ps * ps / 2).clamp(15_000, 450_000)
}

#[derive(Debug, Clone, PartialEq)]
pub struct OwnedCar {
    pub uid: u32,
    pub car_id: String,
    pub paint_idx: u16,
    pub mileage_km: f32,
    /// `0.0` (degraded) .. `1.0` (fresh oil change).
    pub oil_health: f32,
    /// `0.0` (dirty) .. `1.0` (washed).
    pub cleanliness: f32,
    /// `0.0` (fresh) .. `1.0` (fatigued chassis).
    pub chassis_wear: f32,
    pub rear_wing: bool,
    pub parts: [u8; PART_COUNT],
    /// Bitmask of owned [`TireCompound`] indices.
    pub tire_owned: u16,
    pub tire_equipped: u8,
    /// `0` = factory final drive, otherwise `ratio * 100` (e.g. `410` = `4.10`).
    pub final_drive_x100: u16,
    /// User-tuned downforce units (`0..=30` -> `0.0..=1.2`).
    pub df_front: u8,
    pub df_rear: u8,
    /// Spring stiffness × 10 (`10` = `1.0`).
    pub spring_x10: u8,
    /// LSD lock percent (`0..=100`).
    pub lsd_pct: u8,
}

impl OwnedCar {
    pub fn new_car(uid: u32, car_id: String, paint_idx: u16) -> Self {
        Self {
            uid,
            car_id,
            paint_idx,
            mileage_km: 0.0,
            oil_health: 0.90,
            cleanliness: 1.0,
            chassis_wear: 0.0,
            rear_wing: false,
            parts: [0; PART_COUNT],
            tire_owned: 1 << TireCompound::SportsMedium.index(),
            tire_equipped: TireCompound::SportsMedium.index(),
            final_drive_x100: 0,
            df_front: 0,
            df_rear: 0,
            spring_x10: 10,
            lsd_pct: 25,
        }
    }

    pub fn owns_tire(&self, c: TireCompound) -> bool {
        (self.tire_owned & (1 << c.index())) != 0
    }

    pub fn to_tuning_setup(
        &self,
        rec: Option<&CarSpecRecord>,
        db: Option<&SpecDatabase>,
    ) -> TuningSetup {
        let db_parts = rec.and_then(|r| db.and_then(|d| d.part_catalogs.get(&r.label).map(Vec::as_slice)));
        let factory_turbo = rec.is_some_and(|r| {
            let a = r.aspiration.to_ascii_uppercase();
            a.contains("TURBO") || a == "TB" || a == "TT"
        });
        let mut pwr = 1.0f32;
        let mut mass = 1.0f32;
        // Fresh oil gives +5% boost; neglected oil costs up to -5%.
        if self.oil_health >= 0.70 {
            pwr *= 1.05;
        } else {
            pwr *= 0.95 + (self.oil_health.clamp(0.0, 0.70) / 0.70) * 0.10;
        }
        for slot in PartSlot::ALL {
            let st = self.parts[slot as usize];
            if st == 0 {
                continue;
            }
            let offer = resolve_part_offer(slot, st, db_parts);
            if offer.power_mul > 100 {
                pwr *= f32::from(offer.power_mul) * 0.01;
            }
            if offer.mass_pct < 100 {
                mass *= f32::from(offer.mass_pct) * 0.01;
            }
        }
        let brake_mul = if self.parts[PartSlot::Brake as usize] > 0 {
            1.28
        } else {
            1.0
        };
        let susp_stage = self.parts[PartSlot::Suspension as usize];
        let susp_base = 1.0 + f32::from(susp_stage) * 0.08;
        let rigidity = 1.0 - self.chassis_wear.clamp(0.0, 1.0) * 0.12;
        let user_spring = (f32::from(self.spring_x10.clamp(7, 17)) * 0.1) * susp_base * rigidity;
        let lsd_stage = self.parts[PartSlot::Lsd as usize];
        let lsd_lock = if lsd_stage > 0 {
            (f32::from(self.lsd_pct.min(100)) * 0.01).max(0.25 + f32::from(lsd_stage) * 0.12)
        } else {
            f32::from(self.lsd_pct.min(100)) * 0.01
        };
        let df_f = f32::from(self.df_front.min(30)) * 0.03;
        let df_r = (if self.rear_wing { 0.35 } else { 0.0 }) + f32::from(self.df_rear.min(30)) * 0.04;
        let nos_n = if self.parts[PartSlot::Nos as usize] > 0 {
            3_800.0
        } else {
            0.0
        };
        let is_turbo = factory_turbo || self.parts[PartSlot::Turbo as usize] > 0;
        let final_drive_override = if self.final_drive_x100 >= 220 && self.final_drive_x100 <= 620 {
            Some(f32::from(self.final_drive_x100) * 0.01)
        } else {
            None
        };
        TuningSetup {
            power_mul: pwr.clamp(0.85, 2.75),
            mass_mul: mass.clamp(0.76, 1.0),
            brake_mul,
            downforce_front: df_f,
            downforce_rear: df_r,
            final_drive_override,
            spring_stiffness: user_spring.clamp(0.65, 1.85),
            lsd_lock: lsd_lock.clamp(0.0, 1.0),
            nos_boost_n: nos_n,
            tire_compound: TireCompound::from_index(self.tire_equipped),
            muffler_stage: self.parts[PartSlot::Muffler as usize].min(3),
            is_turbo,
            wear_fuel_enabled: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct UsedCarOffer {
    pub car_id: String,
    pub price_cr: u64,
    pub mileage_km: u32,
    pub paint_idx: u16,
    pub discount_pct: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CareerState {
    pub credits: u64,
    pub day: u32,
    pub next_uid: u32,
    pub aspec_points: u32,
    pub bspec_skill: f32,
    pub active_car: usize,
    pub garage: Vec<OwnedCar>,
    /// `event_code -> best medal (1=Gold, 2=Silver, 3=Bronze)`.
    pub event_trophies: BTreeMap<String, u8>,
    pub series_cleared: BTreeSet<String>,
    /// `license_code -> best medal (1=Gold, 2=Silver, 3=Bronze)`.
    pub license_medals: BTreeMap<String, u8>,
    pub mission_cleared: BTreeSet<String>,
}

impl Default for CareerState {
    fn default() -> Self {
        Self {
            credits: STARTING_CREDITS,
            day: 1,
            next_uid: 1,
            aspec_points: 0,
            bspec_skill: 0.0,
            active_car: 0,
            garage: Vec::new(),
            event_trophies: BTreeMap::new(),
            series_cleared: BTreeSet::new(),
            license_medals: BTreeMap::new(),
            mission_cleared: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RacePayout {
    pub prize_cr: u64,
    pub bonus_cr: u64,
    pub trophy: Option<u8>,
    pub aspec_gained: u32,
    pub bspec_gained: f32,
    pub prize_car_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LicensePayout {
    pub bonus_cr: u64,
    pub prize_car_id: Option<String>,
    /// `(tier, medal_level)` when completing all tests in a license tier at Bronze(3)/Silver(2)/Gold(1).
    pub tier_cleared: Option<(u8, u8)>,
}

impl CareerState {
    pub fn active(&self) -> Option<&OwnedCar> {
        self.garage.get(self.active_car)
    }

    pub fn active_mut(&mut self) -> Option<&mut OwnedCar> {
        self.garage.get_mut(self.active_car)
    }

    /// Highest earned license tier (`0=None, 1=B, 2=A, 3=IB, 4=IA, 5=S`).
    /// Grants a license tier once the player earns at least 4 medals in that tier.
    pub fn license_level(&self, db: Option<&SpecDatabase>) -> u8 {
        let Some(db) = db else { return 0 };
        let mut counts = [0u8; 5];
        for l in &db.licenses {
            if self.license_medals.contains_key(&l.code) && (l.tier as usize) < 5 {
                counts[l.tier as usize] = counts[l.tier as usize].saturating_add(1);
            }
        }
        let mut lvl = 0u8;
        for (i, &c) in counts.iter().enumerate() {
            let need = db.licenses.iter().filter(|l| l.tier == i as u8).count().clamp(1, 4) as u8;
            if c >= need {
                lvl = (i + 1) as u8;
            }
        }
        lvl
    }

    pub fn buy_car(&mut self, car_id: &str, price_cr: u64, paint_idx: u16) -> Result<usize, &'static str> {
        if self.credits < price_cr {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= price_cr;
        let uid = self.next_uid;
        self.next_uid = self.next_uid.saturating_add(1);
        self.garage.push(OwnedCar::new_car(uid, car_id.to_string(), paint_idx));
        self.active_car = self.garage.len() - 1;
        Ok(self.active_car)
    }

    pub fn buy_used_car(&mut self, offer: &UsedCarOffer) -> Result<usize, &'static str> {
        if self.credits < offer.price_cr {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= offer.price_cr;
        let uid = self.next_uid;
        self.next_uid = self.next_uid.saturating_add(1);
        let mut car = OwnedCar::new_car(uid, offer.car_id.clone(), offer.paint_idx);
        car.mileage_km = offer.mileage_km as f32;
        car.oil_health = 0.45;
        car.cleanliness = 0.65;
        car.chassis_wear = (offer.mileage_km as f32 / 140_000.0).clamp(0.08, 0.55);
        self.garage.push(car);
        self.active_car = self.garage.len() - 1;
        Ok(self.active_car)
    }

    pub fn grant_prize_car(&mut self, car_id: &str) -> usize {
        let uid = self.next_uid;
        self.next_uid = self.next_uid.saturating_add(1);
        self.garage.push(OwnedCar::new_car(uid, car_id.to_string(), 0));
        self.garage.len() - 1
    }

    pub fn sell_car(&mut self, idx: usize, base_price_cr: u64) -> Result<u64, &'static str> {
        if self.garage.len() <= 1 {
            return Err("CANNOT SELL LAST CAR");
        }
        if idx >= self.garage.len() {
            return Err("INVALID GARAGE SLOT");
        }
        self.garage.remove(idx);
        let refund = (base_price_cr * 35 / 100).max(500);
        self.credits = self.credits.saturating_add(refund);
        if self.active_car >= self.garage.len() {
            self.active_car = self.garage.len() - 1;
        }
        Ok(refund)
    }

    pub fn repaint_active(&mut self, new_paint: u16) -> Result<(), &'static str> {
        if self.active().is_none() {
            return Err("NO ACTIVE CAR");
        }
        if self.credits < REPAINT_PRICE_CR {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= REPAINT_PRICE_CR;
        if let Some(c) = self.active_mut() {
            c.paint_idx = new_paint;
        }
        Ok(())
    }

    pub fn gt_auto_wash(&mut self) -> Result<(), &'static str> {
        let Some(c) = self.active() else { return Err("NO ACTIVE CAR"); };
        if c.cleanliness >= 0.99 {
            return Err("ALREADY CLEAN");
        }
        if self.credits < WASH_PRICE_CR {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= WASH_PRICE_CR;
        self.garage[self.active_car].cleanliness = 1.0;
        Ok(())
    }

    pub fn gt_auto_oil(&mut self) -> Result<(), &'static str> {
        let Some(c) = self.active() else { return Err("NO ACTIVE CAR"); };
        if c.oil_health >= 0.99 {
            return Err("OIL IS FRESH");
        }
        if self.credits < OIL_PRICE_CR {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= OIL_PRICE_CR;
        self.garage[self.active_car].oil_health = 1.0;
        Ok(())
    }

    pub fn gt_auto_chassis(&mut self) -> Result<(), &'static str> {
        let Some(c) = self.active() else { return Err("NO ACTIVE CAR"); };
        if c.chassis_wear <= 0.02 {
            return Err("CHASSIS IS FRESH");
        }
        if self.credits < CHASSIS_PRICE_CR {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= CHASSIS_PRICE_CR;
        self.garage[self.active_car].chassis_wear = 0.0;
        Ok(())
    }

    pub fn gt_auto_wing(&mut self) -> Result<(), &'static str> {
        let Some(c) = self.active() else { return Err("NO ACTIVE CAR"); };
        if c.rear_wing {
            return Err("WING INSTALLED");
        }
        if self.credits < WING_PRICE_CR {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= WING_PRICE_CR;
        let car = &mut self.garage[self.active_car];
        car.rear_wing = true;
        car.df_rear = car.df_rear.max(12);
        Ok(())
    }

    pub fn buy_part(&mut self, offer: PartOffer) -> Result<(), &'static str> {
        let Some(cur) = self.active().map(|c| c.parts[offer.slot as usize]) else {
            return Err("NO ACTIVE CAR");
        };
        if offer.stage <= cur {
            return Err("ALREADY INSTALLED");
        }
        if self.credits < offer.price_cr {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= offer.price_cr;
        let car = &mut self.garage[self.active_car];
        // Aspiration upgrades (Turbo / Supercharger / NA Tune) are mutually exclusive.
        match offer.slot {
            PartSlot::Turbo => {
                car.parts[PartSlot::Supercharger as usize] = 0;
                car.parts[PartSlot::NaTune as usize] = 0;
            }
            PartSlot::Supercharger => {
                car.parts[PartSlot::Turbo as usize] = 0;
                car.parts[PartSlot::NaTune as usize] = 0;
            }
            PartSlot::NaTune => {
                car.parts[PartSlot::Turbo as usize] = 0;
                car.parts[PartSlot::Supercharger as usize] = 0;
            }
            _ => {}
        }
        car.parts[offer.slot as usize] = offer.stage;
        Ok(())
    }

    pub fn buy_or_equip_tire(&mut self, compound: TireCompound) -> Result<bool, &'static str> {
        let Some(owned) = self.active().map(|c| c.owns_tire(compound)) else {
            return Err("NO ACTIVE CAR");
        };
        if owned {
            self.garage[self.active_car].tire_equipped = compound.index();
            return Ok(false);
        }
        let price = tire_price_cr(compound);
        if self.credits < price {
            return Err("NOT ENOUGH CREDITS");
        }
        self.credits -= price;
        let car = &mut self.garage[self.active_car];
        car.tire_owned |= 1 << compound.index();
        car.tire_equipped = compound.index();
        Ok(true)
    }

    pub fn check_event_entry(
        &self,
        ev: &RaceEventRecord,
        rec: Option<&CarSpecRecord>,
        db: Option<&SpecDatabase>,
    ) -> Result<(), String> {
        let Some(car) = self.active() else {
            return Err("No active car".to_string());
        };
        let _ = car;
        if let Some(r) = rec {
            if !ev.drivetrain_req.matches(r.drivetrain_code) {
                return Err(format!("Requires {} drivetrain", ev.drivetrain_req.label()));
            }
            let a = r.aspiration.to_ascii_uppercase();
            let forced = a.contains("TURBO") || a == "TB" || a == "TT" || a.contains("SC")
                || self.active().is_some_and(|c| {
                    c.parts[PartSlot::Turbo as usize] > 0 || c.parts[PartSlot::Supercharger as usize] > 0
                });
            if ev.aspiration_req == 1 && forced {
                return Err("Requires NA engine".to_string());
            }
            if ev.aspiration_req == 2 && !forced {
                return Err("Requires Turbo/SC".to_string());
            }
        }
        // Soft-enforce licenses only for high tiers if the player has zero progress;
        // beginner & pro events remain approachable for smooth gameplay.
        if ev.license_req >= 3 {
            let have = self.license_level(db);
            if have + 2 < ev.license_req {
                return Err(format!(
                    "Requires License tier {}",
                    opengt4_formats::specdb::LicenseTestRecord::tier_label(ev.license_req - 1)
                ));
            }
        }
        Ok(())
    }

    pub fn apply_drive_wear(&mut self, distance_km: f32) {
        let d = distance_km.clamp(0.0, 500.0);
        if let Some(c) = self.active_mut() {
            c.mileage_km += d;
            c.oil_health = (c.oil_health - d / 500.0).clamp(0.0, 1.0);
            c.cleanliness = (c.cleanliness - d / 120.0).clamp(0.1, 1.0);
            c.chassis_wear = (c.chassis_wear + d / 40_000.0).clamp(0.0, 1.0);
        }
        self.day = self.day.saturating_add(1);
    }

    pub fn record_event_finish(
        &mut self,
        ev: &RaceEventRecord,
        rank_1_based: usize,
        distance_km: f32,
        aspec_pts: u32,
        is_bspec: bool,
        available_cars: &[String],
        db: Option<&SpecDatabase>,
    ) -> RacePayout {
        self.apply_drive_wear(distance_km);
        let prize_cr = match rank_1_based {
            1 => u64::from(ev.prize_cr[0]),
            2 => u64::from(ev.prize_cr[1]),
            3 => u64::from(ev.prize_cr[2]),
            _ => 0,
        };
        let trophy = if (1..=3).contains(&rank_1_based) {
            let m = rank_1_based as u8;
            let entry = self.event_trophies.entry(ev.code.clone()).or_insert(m);
            if m < *entry {
                *entry = m;
            }
            Some(m)
        } else {
            None
        };
        let (aspec_gained, bspec_gained) = if rank_1_based == 1 {
            if is_bspec {
                let g = (12.0 + f32::from(ev.ai_level) * 0.15).min(45.0);
                self.bspec_skill = (self.bspec_skill + g).min(10_000.0);
                (0, g)
            } else {
                let g = aspec_pts.clamp(5, 200);
                self.aspec_points = self.aspec_points.saturating_add(g);
                (g, 0.0)
            }
        } else if is_bspec && rank_1_based <= 3 {
            let g = 5.0;
            self.bspec_skill = (self.bspec_skill + g).min(10_000.0);
            (0, g)
        } else {
            (0, 0.0)
        };
        let mut bonus_cr = 0u64;
        let mut prize_car_id = None;
        if rank_1_based == 1 && !self.series_cleared.contains(&ev.series_code) {
            self.series_cleared.insert(ev.series_code.clone());
            bonus_cr = u64::from(ev.prize_cr[0]) * 2;
            // Award a deterministic non-owned prize car from the mounted pack when possible.
            if !available_cars.is_empty() {
                let owned: HashSet<&str> = self.garage.iter().map(|c| c.car_id.as_str()).collect();
                let mut pool: Vec<&String> = available_cars
                    .iter()
                    .filter(|c| !owned.contains(c.as_str()))
                    .collect();
                if pool.is_empty() {
                    pool = available_cars.iter().collect();
                }
                pool.sort_by_key(|c| dealership_price_cr(db.and_then(|d| d.car(c))));
                let h = fnv1a_u32(ev.series_code.as_bytes()) as usize;
                let tier_hi = ((ev.hall as usize + 1) * pool.len() / 5).clamp(1, pool.len());
                let pick = pool[h % tier_hi].clone();
                self.grant_prize_car(&pick);
                prize_car_id = Some(pick);
            }
        }
        self.credits = self.credits.saturating_add(prize_cr + bonus_cr);
        RacePayout {
            prize_cr,
            bonus_cr,
            trophy,
            aspec_gained,
            bspec_gained,
            prize_car_id,
        }
    }

    pub fn record_license_finish(&mut self, code: &str, medal: u8) -> u64 {
        self.day = self.day.saturating_add(1);
        if medal == 0 || medal > 3 {
            return 0;
        }
        let prev = self.license_medals.get(code).copied().unwrap_or(99);
        if medal < prev {
            self.license_medals.insert(code.to_string(), medal);
            let bonus = match medal {
                1 => 2_500,
                2 => 1_200,
                _ => 600,
            };
            self.credits = self.credits.saturating_add(bonus);
            bonus
        } else {
            0
        }
    }

    /// Record a license test completion, granting per-test credit rewards AND checking
    /// All-Bronze / All-Silver / All-Gold tier completion for deterministic License Prize Cars.
    pub fn record_license_finish_full(
        &mut self,
        test: &LicenseTestRecord,
        medal: u8,
        available_cars: &[String],
        db: Option<&SpecDatabase>,
    ) -> LicensePayout {
        let bonus_cr = self.record_license_finish(&test.code, medal);
        if medal == 0 || medal > 3 {
            return LicensePayout {
                bonus_cr: 0,
                prize_car_id: None,
                tier_cleared: None,
            };
        }
        let mut prize_car_id = None;
        let mut tier_cleared = None;
        if let Some(db) = db {
            let tier_tests: Vec<&LicenseTestRecord> =
                db.licenses.iter().filter(|l| l.tier == test.tier).collect();
            if !tier_tests.is_empty() {
                // Evaluate All-Bronze (3), All-Silver (2), and All-Gold (1) in ascending prestige.
                for target_medal in [3u8, 2u8, 1u8] {
                    let all_met = tier_tests.iter().all(|l| {
                        self.license_medals
                            .get(&l.code)
                            .is_some_and(|&m| m >= 1 && m <= target_medal)
                    });
                    if !all_met {
                        continue;
                    }
                    let key = format!("lic_tier_{}_m{}", test.tier, target_medal);
                    if self.series_cleared.insert(key) {
                        tier_cleared = Some((test.tier, target_medal));
                        if !available_cars.is_empty() {
                            let owned: HashSet<&str> =
                                self.garage.iter().map(|c| c.car_id.as_str()).collect();
                            let mut pool: Vec<&String> = available_cars
                                .iter()
                                .filter(|c| !owned.contains(c.as_str()))
                                .collect();
                            if pool.is_empty() {
                                pool = available_cars.iter().collect();
                            }
                            pool.sort_by_key(|c| dealership_price_cr(db.car(c)));
                            let prestige = ((test.tier as usize) * 3 + (4 - target_medal as usize))
                                .clamp(1, 18);
                            let band_hi = (pool.len() * prestige / 18).clamp(1, pool.len());
                            let band_lo = (band_hi * 2 / 3).min(band_hi - 1);
                            let h = fnv1a_u32(
                                format!("lic_prize:{}:{target_medal}", test.tier).as_bytes(),
                            ) as usize;
                            let idx = band_lo + (h % (band_hi - band_lo).max(1));
                            let pick = pool[idx.min(pool.len() - 1)].clone();
                            self.grant_prize_car(&pick);
                            prize_car_id = Some(pick);
                        }
                    }
                }
            }
        }
        LicensePayout {
            bonus_cr,
            prize_car_id,
            tier_cleared,
        }
    }

    /// Return `(bronze_plus, silver_plus, gold, total)` completion counts for a license tier (`0=B..4=S`).
    pub fn license_tier_progress(&self, tier: u8, db: Option<&SpecDatabase>) -> (usize, usize, usize, usize) {
        let Some(db) = db else {
            return (0, 0, 0, 0);
        };
        let mut bronze = 0usize;
        let mut silver = 0usize;
        let mut gold = 0usize;
        let mut total = 0usize;
        for l in db.licenses.iter().filter(|l| l.tier == tier) {
            total += 1;
            if let Some(&m) = self.license_medals.get(&l.code) {
                if (1..=3).contains(&m) {
                    bronze += 1;
                    if m <= 2 {
                        silver += 1;
                    }
                    if m == 1 {
                        gold += 1;
                    }
                }
            }
        }
        (bronze, silver, gold, total)
    }

    pub fn record_mission_finish(&mut self, code: &str, cleared: bool) -> u64 {
        self.day = self.day.saturating_add(1);
        if cleared && self.mission_cleared.insert(code.to_string()) {
            let bonus = 5_000;
            self.credits = self.credits.saturating_add(bonus);
            self.aspec_points = self.aspec_points.saturating_add(50);
            bonus
        } else {
            0
        }
    }
}

/// Deterministic weekly-rotating Used Car Lot grounded in `SpecDB` prices.
/// Guarantees affordable starter options (`<= 10,000 Cr`) from the mounted catalog.
pub fn used_car_lot(
    day: u32,
    db: Option<&SpecDatabase>,
    available_cars: &[String],
) -> Vec<UsedCarOffer> {
    if available_cars.is_empty() {
        return Vec::new();
    }
    let week = day / 7;
    let mut sorted: Vec<(&String, u64)> = available_cars
        .iter()
        .map(|cid| (cid, dealership_price_cr(db.and_then(|d| d.car(cid)))))
        .collect();
    sorted.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));

    let mut out = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    // Always include up to 3 entry-level bargains so a 10,000 Cr starter can buy on Day 1.
    for (i, (cid, base)) in sorted.iter().take(6).enumerate() {
        if out.len() >= 3 {
            break;
        }
        let h = fnv1a_u32(format!("{week}:{cid}:{i}").as_bytes());
        let disc = (42 + (h % 28)) as u8; // 42..=69% off
        let mut price = (*base * u64::from(100 - disc) / 100 / 10) * 10;
        if out.len() < 2 && price > 9_500 {
            price = 6_800 + u64::from(h % 22) * 100;
        }
        let actual_disc = if *base > price {
            ((*base - price) * 100 / *base).min(85) as u8
        } else {
            disc
        };
        let km = 28_000 + (h % 62_000);
        out.push(UsedCarOffer {
            car_id: (*cid).clone(),
            price_cr: price.max(2_500),
            mileage_km: km,
            paint_idx: (h >> 16) as u16,
            discount_pct: actual_disc,
        });
        seen.insert(cid.as_str());
    }

    // Fill up to 16 total slots rotating deterministically by week.
    let target = available_cars.len().min(16);
    let mut idx = (fnv1a_u32(&week.to_le_bytes()) as usize) % sorted.len();
    let step = (sorted.len() / target).max(1);
    for _ in 0..sorted.len() {
        if out.len() >= target {
            break;
        }
        let (cid, base) = sorted[idx];
        idx = (idx + step + 1) % sorted.len();
        if seen.contains(cid.as_str()) {
            continue;
        }
        let h = fnv1a_u32(format!("{week}:{cid}").as_bytes());
        let disc = (30 + (h % 36)) as u8; // 30..=65% off
        let price = (base * u64::from(100 - disc) / 100 / 10) * 10;
        let km = 12_000 + (h % 78_000);
        out.push(UsedCarOffer {
            car_id: cid.clone(),
            price_cr: price.max(2_800),
            mileage_km: km,
            paint_idx: (h >> 16) as u16,
            discount_pct: disc,
        });
        seen.insert(cid.as_str());
    }
    out.sort_by_key(|o| o.price_cr);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CourseCategory {
    #[default]
    All,
    Real,
    City,
    DirtSnow,
    Wet,
    Special,
}

/// True for license-only / Coffee Break / drag / straight test-strip venues that should stay out
/// of default Arcade & Track Day racing lists while remaining playable via License Tests or the
/// explicit `Special` category.
pub fn is_special_training_course(code: &str) -> bool {
    let lc = code.to_ascii_lowercase();
    let base = lc.strip_prefix("r_").unwrap_or(&lc);
    base.starts_with("gymkhana")
        || base.starts_with("testcourse_")
        || base.ends_with("_slalom")
        || matches!(base, "lasvegas" | "20r60r" | "kashiwa")
}

impl CourseCategory {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Real,
            Self::Real => Self::City,
            Self::City => Self::DirtSnow,
            Self::DirtSnow => Self::Wet,
            Self::Wet => Self::Special,
            Self::Special => Self::All,
        }
    }

    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::All, false) => "ALL",
            (Self::All, true) => "全部",
            (Self::Real, false) => "CIRCUIT",
            (Self::Real, true) => "赛道",
            (Self::City, false) => "CITY",
            (Self::City, true) => "街道",
            (Self::DirtSnow, false) => "DIRT/SNOW",
            (Self::DirtSnow, true) => "沙雪",
            (Self::Wet, false) => "WET",
            (Self::Wet, true) => "雨战",
            (Self::Special, false) => "SPECIAL",
            (Self::Special, true) => "特训",
        }
    }

    pub fn matches(self, course_code: &str) -> bool {
        if self == Self::All {
            return !is_special_training_course(course_code);
        }
        classify_course_category(course_code) == self
    }
}

pub fn classify_course_category(code: &str) -> CourseCategory {
    if is_special_training_course(code) {
        return CourseCategory::Special;
    }
    let lc = code.to_ascii_lowercase();
    if lc.contains("wet") || lc.contains("rain") {
        return CourseCategory::Wet;
    }
    for kw in ["snow", "ice", "dirt", "canyon", "tahiti", "chamonix", "cathedral", "swiss", "rally", "smoky", "yosemite", "smtsouth"] {
        if lc.contains(kw) {
            return CourseCategory::DirtSnow;
        }
    }
    for kw in [
        "hongkong", "seoul", "tokyo", "newyork", "seattle", "paris", "opera", "citta", "costa",
        "capri", "assisi", "route", "special", "monaco", "r246", "cote", "george", "akasaka",
    ] {
        if lc.contains(kw) {
            return CourseCategory::City;
        }
    }
    CourseCategory::Real
}

/// Driving test rules for the license menu and the simulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseArchetype {
    /// Standing/rolling sector or full-lap time attack chasing a synthesized Gold-pace ghost.
    SectorTimeAttack,
    /// Starting & Braking drill: accelerate hard and come to a full stop inside a 36 m red box.
    BrakingZone,
    /// Clear the specified number of traffic cones in an open arena.
    KnockDown(u8),
    /// Stop in a marked bay after navigating around obstacles.
    ConeStop,
    /// Technical Cone Slalom: weave cleanly around alternating traffic cones without knocking any.
    ConeSlalom,
    /// Guide-Lap Pace Car drill: follow the strobe-lit Pace Car closely without passing or hitting it.
    PaceCar,
}

impl LicenseArchetype {
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::KnockDown(_), false) => "CLEAR CONES",
            (Self::KnockDown(_), true) => "撞倒锥桶",
            (Self::ConeStop, false) => "SLALOM STOP",
            (Self::ConeStop, true) => "绕桩刹停",
            (Self::SectorTimeAttack, false) => "TIME ATTACK",
            (Self::SectorTimeAttack, true) => "计时挑战",
            (Self::BrakingZone, false) => "STOP BOX",
            (Self::BrakingZone, true) => "红框刹停",
            (Self::ConeSlalom, false) => "CONE SLALOM",
            (Self::ConeSlalom, true) => "雪糕筒绕桩",
            (Self::PaceCar, false) => "PACE CAR",
            (Self::PaceCar, true) => "领航车跟跑",
        }
    }
}

/// Prefer the race record to the tier fallback. Slalom courses share the sector finish type.
pub fn license_archetype_for(test: &LicenseTestRecord) -> LicenseArchetype {
    if test.course_code.split('_').any(|part| part == "slalom") {
        return LicenseArchetype::ConeSlalom;
    }
    match test.settings.map(|s| s.finish) {
        Some(LicenseFinish::KnockDown(n)) => LicenseArchetype::KnockDown(n),
        Some(LicenseFinish::Stop) if test.tier == 5 => LicenseArchetype::ConeStop,
        Some(LicenseFinish::Stop) => LicenseArchetype::BrakingZone,
        Some(LicenseFinish::GuideLap) => LicenseArchetype::PaceCar,
        Some(LicenseFinish::Lap | LicenseFinish::Sector) => LicenseArchetype::SectorTimeAttack,
        None => license_test_archetype(test.tier, test.number),
    }
}

/// Fallback for datasets that predate race settings.
pub fn license_test_archetype(tier: u8, number: u8) -> LicenseArchetype {
    match (tier, number) {
        (0, 1 | 2 | 6 | 7) => LicenseArchetype::BrakingZone,
        (2, 6 | 7) | (5, _) => LicenseArchetype::ConeSlalom,
        (0..=3, 5 | 10 | 15) => LicenseArchetype::PaceCar,
        _ => LicenseArchetype::SectorTimeAttack,
    }
}

/// Compute realistic target distance (meters), rolling-start flag, and `[gold, silver, bronze]`
/// target times (seconds) for license tests based on tier (`0=B..4=S`), test number,
/// and mounted track length.
pub fn license_test_parameters(track_length: f32, tier: u8, number: u8) -> (f32, bool, [f32; 3]) {
    let tl = track_length.clamp(800.0, 25_000.0);
    let arch = license_test_archetype(tier, number);
    if arch == LicenseArchetype::BrakingZone {
        let stop_dist = match (tier, number) {
            (0, 1) => 220.0f32.min(tl * 0.45),
            (0, 2) => 360.0f32.min(tl * 0.55),
            _ => 520.0f32.min(tl * 0.65),
        };
        let gold = (stop_dist / 22.0 + 4.8).max(11.5);
        return (stop_dist, false, [gold, gold * 1.07, gold * 1.16]);
    }
    if arch == LicenseArchetype::ConeSlalom {
        let slalom_dist = (380.0 + f32::from(tier) * 70.0).min(tl * 0.65);
        let gold = (slalom_dist / 24.5 + 3.4).max(14.5);
        return (slalom_dist, false, [gold, gold * 1.06, gold * 1.15]);
    }
    let (target_dist_m, rolling_start) = match tier {
        0 => {
            // National B: starting/braking/cornering fundamentals.
            if number >= 8 {
                (tl.min(3_200.0), false)
            } else {
                let d = (650.0 + f32::from(number.saturating_sub(1)) * 130.0).min(tl * 0.85);
                (d.max(550.0), number >= 5)
            }
        }
        1 => {
            // National A: fast corners & wet/city precision.
            if number >= 8 {
                (tl.min(3_800.0), false)
            } else {
                let d = (850.0 + f32::from(number.saturating_sub(1)) * 165.0).min(tl * 0.90);
                (d.max(700.0), number >= 4)
            }
        }
        2 | 3 => {
            // International B / A: technical sectors & high-speed complexes.
            if number >= 8 {
                (tl.min(4_500.0), true)
            } else {
                let d = (1_100.0 + f32::from(number.saturating_sub(1)) * 210.0).min(tl * 0.92);
                (d.max(900.0), number >= 3)
            }
        }
        _ => {
            // Super License (S): full-lap graduation attacks.
            (tl.min(5_500.0), true)
        }
    };
    let avg_mps = match tier {
        0 => 31.0,
        1 => 35.0,
        2 => 39.0,
        3 => 43.0,
        _ => 47.0,
    };
    let start_pen = if rolling_start { 1.2 } else { 3.2 };
    let gold = (target_dist_m / avg_mps + start_pen).max(12.0);
    let silver = gold * 1.055;
    let bronze = gold * 1.135;
    (target_dist_m, rolling_start, [gold, silver, bronze])
}

/// Fallback distance for a course without decoded section geometry. The menu and the
/// race always share the original target times when present, even on short courses.
pub fn license_test_parameters_for(test: &LicenseTestRecord, track_length: f32) -> (f32, bool, [f32; 3]) {
    let base = license_test_parameters(track_length, test.tier, test.number);
    let rolling = test.settings.map_or(base.1, |s| s.start_speed_kmh != 0);
    let times = test.medal_times_sec.unwrap_or(base.2);
    if test.settings.is_some_and(|s| {
        s.section.is_none()
            && test.tier != 5
            && matches!(s.finish, LicenseFinish::Lap | LicenseFinish::GuideLap)
    }) {
        return (track_length, rolling, times);
    }
    if test.medal_times_sec.is_none() {
        return (base.0, rolling, times);
    }
    let (pace_mps, start_pen) = match license_archetype_for(test) {
        LicenseArchetype::BrakingZone => (22.0f32, 4.8f32),
        LicenseArchetype::ConeSlalom => (24.5, 3.4),
        _ => (
            match test.tier {
                0 => 31.0,
                1 => 35.0,
                2 => 39.0,
                3 => 43.0,
                _ => 47.0,
            },
            if rolling { 1.2 } else { 3.2 },
        ),
    };
    let want = ((times[0] - start_pen).max(4.0) * pace_mps).max(120.0);
    (want.min(track_length.max(1.0) * 0.98), rolling, times)
}

/// Loaner car of a license test: the disc's own loaner (`DEFAULT_PARAM`) when that car is in
/// the mounted catalog, otherwise a tier-appropriate pick from [`pick_license_loaner_car`].
pub fn license_loaner_car(
    test: &LicenseTestRecord,
    available_cars: &[String],
    db: Option<&SpecDatabase>,
) -> Option<String> {
    disc_license_loaner(test, available_cars, db)
        .or_else(|| pick_license_loaner_car(test.tier, test.number, available_cars, db))
}

/// The disc loaner of `test`, if that car is in `available_cars`.
pub fn disc_license_loaner(
    test: &LicenseTestRecord,
    available_cars: &[String],
    db: Option<&SpecDatabase>,
) -> Option<String> {
    let want = test.loaner_car_label.as_deref()?;
    available_cars
        .iter()
        .find(|cid| {
            cid.as_str() == want || db.and_then(|d| d.car(cid)).is_some_and(|r| r.label == want)
        })
        .cloned()
}

/// Deterministically assign a tier-appropriate loaner car from the mounted catalog so any
/// license test is immediately playable (even on Day 1 before purchasing a garage car).
pub fn pick_license_loaner_car(
    tier: u8,
    test_number: u8,
    available_cars: &[String],
    db: Option<&SpecDatabase>,
) -> Option<String> {
    if available_cars.is_empty() {
        return None;
    }
    let mut ranked: Vec<(&String, u32)> = available_cars
        .iter()
        .map(|cid| {
            let ps = db
                .and_then(|d| d.car(cid))
                .map_or(180u32, |r| u32::from(r.peak_ps.max(80)));
            (cid, ps)
        })
        .collect();
    ranked.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));
    let n = ranked.len();
    let (lo_f, hi_f) = match tier {
        0 => (0.00f32, 0.35f32),
        1 => (0.20, 0.55),
        2 => (0.35, 0.72),
        3 => (0.55, 0.88),
        _ => (0.72, 1.00),
    };
    let lo = ((n as f32 * lo_f) as usize).min(n - 1);
    let hi = ((n as f32 * hi_f).ceil() as usize).clamp(lo + 1, n);
    let idx = lo + (usize::from(test_number) % (hi - lo));
    Some(ranked[idx.min(n - 1)].0.clone())
}

/// Format credit integer with ASCII comma grouping (e.g. `12345` -> `"12,345"`).
pub fn format_credits(cr: u64) -> String {
    let s = cr.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

fn fnv1a_u32(bytes: &[u8]) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for &b in bytes {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;
    use opengt4_formats::math::Aabb;
    use opengt4_formats::mdls::WheelPlacement;
    use opengt4_formats::specdb::{DrivetrainReq, EventHallKind};
    use crate::physics::CarSpecs;

    #[test]
    fn career_buy_maintain_tune_and_race_loop() {
        let mut c = CareerState::default();
        assert_eq!(c.credits, 10_000);
        assert_eq!(c.day, 1);

        let cars = vec!["car_a".to_string(), "car_b".to_string(), "car_c".to_string()];
        let lot_w0 = used_car_lot(1, None, &cars);
        assert!(!lot_w0.is_empty());
        assert!(lot_w0[0].price_cr <= 10_000);
        let lot_w1 = used_car_lot(14, None, &cars);
        assert_ne!(lot_w0[0].mileage_km, lot_w1[0].mileage_km);

        c.buy_used_car(&lot_w0[0]).unwrap();
        assert_eq!(c.garage.len(), 1);
        assert!(c.sell_car(0, 10_000).is_err());

        c.gt_auto_wash().unwrap();
        c.gt_auto_oil().unwrap();
        let base_specs = CarSpecs::derive("car_a", Aabb::default(), WheelPlacement::default());
        let before_kw = base_specs.with_tuning(&c.active().unwrap().to_tuning_setup(None, None)).peak_power_kw;

        // Add credits so we can install Turbo Stage 1 and verify PS increases.
        c.credits += 10_000;
        let turbo = resolve_part_offer(PartSlot::Turbo, 1, None);
        c.buy_part(turbo).unwrap();
        let after_kw = base_specs.with_tuning(&c.active().unwrap().to_tuning_setup(None, None)).peak_power_kw;
        assert!(after_kw > before_kw * 1.10, "expected power increase: {before_kw} -> {after_kw}");

        // Win an event: verify credits, trophy, A-Spec points, prize car, and day increment.
        let ev = RaceEventRecord {
            code: "am_test_0001".to_string(),
            series_code: "am_test".to_string(),
            round: 1,
            hall: EventHallKind::Beginner,
            name_en: "Test Cup".to_string(),
            name_zh: String::new(),
            info_zh: String::new(),
            course_code: "c1".to_string(),
            laps: 2,
            entry_count: 6,
            prize_cr: [2_000, 1_000, 500],
            license_req: 0,
            drivetrain_req: DrivetrainReq::Any,
            aspiration_req: 0,
            ai_level: 85,
        };
        let cr_before = c.credits;
        let pay = c.record_event_finish(&ev, 1, 5.0, 40, false, &cars, None);
        assert_eq!(pay.prize_cr, 2_000);
        assert_eq!(pay.trophy, Some(1));
        assert_eq!(c.aspec_points, 40);
        assert!(c.credits > cr_before);
        assert_eq!(c.day, 2);
        assert!(c.garage.len() >= 2);
        assert_eq!(format_credits(12_345_678), "12,345,678");
    }

    #[test]
    fn license_tier_completion_grants_bronze_and_gold_prize_cars() {
        let mut db = SpecDatabase::default();
        db.licenses = vec![
            LicenseTestRecord {
                code: "b0001".into(),
                tier: 0,
                number: 1,
                name_en: "B-1".into(),
                name_zh: "B-1".into(),
                course_code: "c1".into(),
                settings: None,
                medal_times_sec: None,
                loaner_car_label: None,
            },
            LicenseTestRecord {
                code: "b0002".into(),
                tier: 0,
                number: 2,
                name_en: "B-2".into(),
                name_zh: "B-2".into(),
                course_code: "c1".into(),
                settings: None,
                medal_times_sec: None,
                loaner_car_label: None,
            },
        ];
        let cars: Vec<String> = (0..6).map(|i| format!("car_{i}")).collect();
        let mut c = CareerState::default();

        // Clearing only 1 of 2 grants Cr but no tier prize car yet.
        let p1 = c.record_license_finish_full(&db.licenses[0], 3, &cars, Some(&db));
        assert_eq!(p1.bonus_cr, 600);
        assert!(p1.prize_car_id.is_none());

        // Clearing 2nd at Bronze grants All-Bronze tier prize car!
        let p2 = c.record_license_finish_full(&db.licenses[1], 3, &cars, Some(&db));
        assert!(p2.prize_car_id.is_some());
        assert_eq!(p2.tier_cleared, Some((0, 3)));
        assert_eq!(c.garage.len(), 1);

        // Upgrading both to Gold triggers All-Gold prize car!
        let _ = c.record_license_finish_full(&db.licenses[0], 1, &cars, Some(&db));
        let pg = c.record_license_finish_full(&db.licenses[1], 1, &cars, Some(&db));
        assert!(pg.prize_car_id.is_some());
        assert_eq!(pg.tier_cleared, Some((0, 1)));
        assert_eq!(c.garage.len(), 3); // All-Bronze + All-Silver + All-Gold!
        assert_eq!(c.license_tier_progress(0, Some(&db)), (2, 2, 2, 2));
        assert!(pick_license_loaner_car(4, 1, &cars, Some(&db)).is_some());
    }

    #[test]
    fn disc_medal_times_drive_license_distance_and_cap_to_one_lap() {
        let mut t = LicenseTestRecord {
            code: "a0010".into(),
            tier: 1,
            number: 10,
            name_en: String::new(),
            name_zh: String::new(),
            course_code: "c".into(),
            settings: None,
            medal_times_sec: Some([168.0, 171.0, 183.0]),
            loaner_car_label: None,
        };
        // Long enough course: disc times are kept exactly; distance follows the pace model.
        let (d, _, tt) = license_test_parameters_for(&t, 10_000.0);
        assert_eq!(tt, [168.0, 171.0, 183.0]);
        assert!((d - (168.0 - 3.2) * 35.0).abs() < 1.0, "d={d}");
        // A short course caps only the estimated distance.
        let (d2, _, tt2) = license_test_parameters_for(&t, 2_000.0);
        assert!((d2 - 1960.0).abs() < 0.5);
        assert_eq!(tt2, tt);
        // No disc data: falls back to the tier model.
        t.medal_times_sec = None;
        assert_eq!(license_test_parameters_for(&t, 2_000.0), license_test_parameters(2_000.0, 1, 10));
    }

    #[test]
    fn special_training_courses_are_filtered_from_default_racing_lists() {
        for special in [
            "gymkhana",
            "gymkhana_maze",
            "gymkhana_spiral_r",
            "testcourse_100m",
            "testcourse_1000m",
            "fisco_slalom",
            "lasvegas",
            "20r60r",
            "r_20r60r",
            "kashiwa",
        ] {
            assert!(is_special_training_course(special), "{special} should be special");
            assert!(!CourseCategory::All.matches(special), "All must hide {special}");
            assert!(CourseCategory::Special.matches(special), "Special must include {special}");
        }
        for racing in ["circuit_a", "city_route", "wet_circuit", "testcourse", "r_circuit_a"] {
            assert!(!is_special_training_course(racing), "{racing} should be regular");
            assert!(CourseCategory::All.matches(racing), "All must include {racing}");
        }
    }
}
