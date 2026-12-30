/-!
# Why Archipelago's shortcuts are safe

Each theorem here justifies one step that the Rust code takes instead of
recomputing the islands. The code names the theorem next to the step.

Only Lean itself is needed: `lean Archipelago.lean`. The proofs are about the
ideas, not about the Rust source; the tests in `tests/model.rs` check that the
source follows them.
-/

namespace Archipelago

variable {α : Type}

/-- A set of links. Direction is ignored by `Conn`. -/
abbrev Links (α : Type) := α → α → Prop

/-- `a` and `b` are on the same island. -/
inductive Conn (G : Links α) : α → α → Prop
  | refl (a) : Conn G a a
  | step {a b c} : G a b ∨ G b a → Conn G b c → Conn G a c

namespace Conn
variable {G H : Links α} {a b c : α}

theorem link (h : G a b) : Conn G a b := .step (.inl h) (.refl b)

theorem trans (h : Conn G a b) (k : Conn G b c) : Conn G a c := by
  induction h with
  | refl => exact k
  | step e _ ih => exact .step e (ih k)

theorem symm (h : Conn G a b) : Conn G b a := by
  induction h with
  | refl => exact .refl _
  | step e _ ih => exact ih.trans (.step e.symm (.refl _))

/-- If every link of `G` is a connection in `H`, so is every connection. -/
theorem lift (f : ∀ x y, G x y → Conn H x y) (h : Conn G a b) : Conn H a b := by
  induction h with
  | refl => exact .refl _
  | step e _ ih => exact (e.elim (f _ _) fun e => (f _ _ e).symm).trans ih

theorem mono (f : ∀ x y, G x y → H x y) (h : Conn G a b) : Conn H a b :=
  h.lift fun x y e => link (f x y e)

end Conn

/-- `G` with a link between `u` and `v`. -/
def add (G : Links α) (u v : α) : Links α := fun a b => G a b ∨ (a = u ∧ b = v)

/-- `G` without the link between `u` and `v`. -/
def del (G : Links α) (u v : α) : Links α :=
  fun a b => G a b ∧ ¬((a = u ∧ b = v) ∨ (a = v ∧ b = u))

variable {G : Links α} {u v a b x : α}

/-! ## Adding a link -/

/-- A link inside an island changes nothing, so it is stored as a spare. -/
theorem add_inside (h : Conn G u v) : Conn (add G u v) a b ↔ Conn G a b := by
  constructor
  · apply Conn.lift
    rintro x y (e | ⟨rfl, rfl⟩)
    · exact .link e
    · exact h
  · exact Conn.mono fun _ _ e => .inl e

/-- A link between two islands joins exactly those two, so one merge of two
trees, sizes and totals is the whole update. -/
theorem add_across :
    Conn (add G u v) a b ↔
      Conn G a b ∨ (Conn G a u ∧ Conn G v b) ∨ (Conn G a v ∧ Conn G u b) := by
  constructor
  · intro h
    induction h with
    | refl => exact .inl (.refl _)
    | step e _ ih =>
      rcases e with (e | ⟨rfl, rfl⟩) | (e | ⟨rfl, rfl⟩)
      · have e := Conn.link e
        rcases ih with h | ⟨h, k⟩ | ⟨h, k⟩
        · exact .inl (e.trans h)
        · exact .inr (.inl ⟨e.trans h, k⟩)
        · exact .inr (.inr ⟨e.trans h, k⟩)
      · rcases ih with h | ⟨_, k⟩ | ⟨_, k⟩
        · exact .inr (.inl ⟨.refl _, h⟩)
        · exact .inr (.inl ⟨.refl _, k⟩)
        · exact .inl k
      · have e := (Conn.link e).symm
        rcases ih with h | ⟨h, k⟩ | ⟨h, k⟩
        · exact .inl (e.trans h)
        · exact .inr (.inl ⟨e.trans h, k⟩)
        · exact .inr (.inr ⟨e.trans h, k⟩)
      · rcases ih with h | ⟨_, k⟩ | ⟨_, k⟩
        · exact .inr (.inr ⟨.refl _, h⟩)
        · exact .inl k
        · exact .inr (.inr ⟨.refl _, k⟩)
  · have up {x y} : Conn G x y → Conn (add G u v) x y := Conn.mono fun _ _ e => .inl e
    have new : Conn (add G u v) u v := .link (.inr ⟨rfl, rfl⟩)
    rintro (h | ⟨h, k⟩ | ⟨h, k⟩)
    · exact up h
    · exact (up h).trans (new.trans (up k))
    · exact (up h).trans (new.symm.trans (up k))

/-! ## Removing a link -/

/-- If the ends stay connected, nothing changes. This covers removing a spare,
and removing a tree link once any replacement has been found. -/
theorem remove_spare (h : Conn (del G u v) u v) :
    Conn (del G u v) a b ↔ Conn G a b := by
  constructor
  · exact Conn.mono fun _ _ e => e.1
  · apply Conn.lift
    intro x y e
    by_cases k : (x = u ∧ y = v) ∨ (x = v ∧ y = u)
    · rcases k with ⟨rfl, rfl⟩ | ⟨rfl, rfl⟩
      · exact h
      · exact h.symm
    · exact .link ⟨e, k⟩

/-- Otherwise the island becomes two and no more: everything on it is still with
`u` or still with `v`, and nothing is with both. -/
theorem split_in_two (h : ¬ Conn (del G u v) u v) (hx : Conn G u x) :
    (Conn (del G u v) u x ∨ Conn (del G u v) v x) ∧
      ¬(Conn (del G u v) u x ∧ Conn (del G u v) v x) := by
  refine ⟨?_, fun ⟨p, q⟩ => h (p.trans q.symm)⟩
  suffices H : ∀ {a}, Conn G a x →
      Conn (del G u v) a x ∨ Conn (del G u v) u x ∨ Conn (del G u v) v x from
    (H hx).elim .inl id
  intro a h
  clear hx
  induction h with
  | refl => exact .inl (.refl _)
  | @step a b c e _ ih =>
    rcases ih with ih | ih
    · by_cases k : (a = u ∧ b = v) ∨ (a = v ∧ b = u)
      · rcases k with ⟨_, rfl⟩ | ⟨_, rfl⟩
        · exact .inr (.inr ih)
        · exact .inr (.inl ih)
      · refine .inl (.step ?_ ih)
        rcases e with e | e
        · exact .inl ⟨e, k⟩
        · refine .inr ⟨e, ?_⟩
          rintro (⟨p, q⟩ | ⟨p, q⟩)
          · exact k (.inr ⟨q, p⟩)
          · exact k (.inl ⟨q, p⟩)
    · exact .inr ih

/-- If no link leaves a set, no connection does. So once the few spares of the
smaller half have all been seen to stay inside it, the search can stop there and
moves nothing up a level. -/
theorem no_way_out {S : α → Prop} (closed : ∀ x y, G x y → (S x ↔ S y))
    (ha : S a) (h : Conn G a b) : S b := by
  induction h with
  | refl => exact ha
  | step e _ ih =>
    exact ih (e.elim (fun e => (closed _ _ e).1 ha) fun e => (closed _ _ e).2 ha)

/-! ## Levels -/

/-- The smaller half of a tree fits the size limit of the next level, so its
edges may move up. -/
theorem smaller_half_fits {i s t n : Nat} (h : 2 ^ i * (s + t) ≤ n) (hs : s ≤ t) :
    2 ^ (i + 1) * s ≤ n := by
  have : 2 ^ (i + 1) * s = 2 ^ i * (s + s) := by
    rw [Nat.pow_succ, Nat.mul_assoc, Nat.two_mul]
  rw [this]
  exact Nat.le_trans (Nat.mul_le_mul_left _ (by omega)) h

/-- So an edge moves up at most `log2 n` times, ever. -/
theorem few_levels {i s n : Nat} (hs : 1 ≤ s) (h : 2 ^ i * s ≤ n) : i ≤ Nat.log2 n := by
  have h1 : 2 ^ i ≤ n := Nat.le_trans (Nat.le_mul_of_pos_right _ hs) h
  have h2 : n ≠ 0 := by have := Nat.two_pow_pos i; omega
  exact (Nat.le_log2 h2).2 h1

/-! ## Walks

A tree of links is stored as the walk around it. An entry is a vertex or an arc,
which is one direction of a link. -/

inductive Entry (α : Type)
  | vertex (v : α)
  | arc (a b : α)

/-- The walk starts at one place and ends at another, and every entry is where
the walk has got to. -/
def Goes : α → List (Entry α) → α → Prop
  | s, [], t => s = t
  | s, .vertex v :: w, t => v = s ∧ Goes s w t
  | s, .arc a b :: w, t => a = s ∧ Goes b w t

theorem goes_append {xs ys : List (Entry α)} {s t : α} :
    Goes s (xs ++ ys) t ↔ ∃ m, Goes s xs m ∧ Goes m ys t := by
  induction xs generalizing s with
  | nil => simp [Goes]
  | cons e xs ih =>
    cases e <;> simp only [List.cons_append, Goes, ih] <;>
      exact ⟨fun ⟨h, m, k⟩ => ⟨m, ⟨h, k.1⟩, k.2⟩, fun ⟨m, h, k⟩ => ⟨h.1, m, h.2, k⟩⟩

/-- A walk only visits one island. -/
theorem goes_conn {w : List (Entry α)} {s t : α} (h : Goes s w t)
    (links : ∀ a b, .arc a b ∈ w → G a b ∨ G b a) :
    Conn G s t ∧ ∀ v, .vertex v ∈ w → Conn G s v := by
  induction w generalizing s with
  | nil => exact ⟨h ▸ .refl _, by simp⟩
  | cons e w ih =>
    cases e with
    | vertex v =>
      obtain ⟨rfl, h⟩ := h
      have ih := ih h fun a b m => links a b (.tail _ m)
      refine ⟨ih.1, fun x m => ?_⟩
      cases m with
      | head => exact .refl _
      | tail _ m => exact ih.2 x m
    | arc a b =>
      obtain ⟨rfl, h⟩ := h
      have ih := ih h fun a b m => links a b (.tail _ m)
      have e := links _ _ (.head _)
      refine ⟨.step e ih.1, fun x m => ?_⟩
      cases m with
      | tail _ m => exact .step e (ih.2 x m)

/-- A round trip can start anywhere along the way. -/
theorem turn_is_tour {xs ys : List (Entry α)} {s v : α} (h : Goes s xs v) (k : Goes v ys s) :
    Goes v (ys ++ xs) v := goes_append.2 ⟨s, k, h⟩

/-- Linking inserts one walk into another at a single point. The larger walk
stays where it is, so the cost depends on the smaller. -/
theorem link_is_tour {xs ys t : List (Entry α)} {s u v : α}
    (h : Goes s xs u) (k : Goes u ys s) (small : Goes v t v) :
    Goes s (xs ++ (.arc u v :: t ++ .arc v u :: ys)) s :=
  goes_append.2 ⟨u, h, rfl, goes_append.2 ⟨v, small, rfl, k⟩⟩

/-- Cutting takes out what lies between the two arcs, and both parts are round
trips again. -/
theorem cut_is_tour {xs ys t : List (Entry α)} {s u v : α}
    (h : Goes s (xs ++ (.arc u v :: t ++ .arc v u :: ys)) s) :
    Goes s (xs ++ ys) s ∧ Goes v t v := by
  obtain ⟨m, h1, h2⟩ := goes_append.1 h
  obtain ⟨rfl, h2⟩ := h2
  obtain ⟨n, h3, rfl, h4⟩ := goes_append.1 h2
  exact ⟨goes_append.2 ⟨_, h1, h4⟩, h3⟩

/-- What a depth-first search finds below a vertex. -/
inductive Below (α : Type)
  | none
  | cons (v : α) (kids rest : Below α)

/-- The entries written on the way down and back up. -/
def Below.walk (p : α) : Below α → List (Entry α)
  | .none => []
  | .cons v kids rest => .arc p v :: .vertex v :: kids.walk v ++ .arc v p :: rest.walk p

/-- A depth-first search writes a round trip directly. This is how a database
opens in linear time. -/
theorem build_is_tour (p : α) (t : Below α) : Goes p (t.walk p) p := by
  induction t generalizing p with
  | none => rfl
  | cons v kids rest ih1 ih2 =>
    exact ⟨rfl, rfl, goes_append.2 ⟨v, ih1 v, rfl, ih2 p⟩⟩

/-! ## Removing many links at once

When a site goes dark, thousands of links expire together. Removing them one at
a time would mend islands with links that are about to go too. -/

/-- Spares first: they can all go at once. Whatever keeps the spanning forest
`F` has the same islands as before, so nothing needs to be looked for. After
this, no search can find a link that is about to go. -/
theorem spares_go_first {F H : Links α} (spans : ∀ a b, Conn G a b → Conn F a b)
    (keeps : ∀ x y, F x y → H x y) (within : ∀ x y, H x y → G x y) :
    Conn H a b ↔ Conn G a b :=
  ⟨Conn.mono within, fun h => (spans _ _ h).mono keeps⟩

/-- Piece `j` has no link to another piece. -/
def Closed {ι : Type} (G : Links α) (piece : α → ι) (j : ι) : Prop :=
  ∀ x y, G x y ∨ G y x → piece x = j → piece y = j

/-- The search takes the smallest piece each time and either joins it to another
or finds that it is closed. The last piece need not be searched at all, however
large it is: if all others are closed, so is it. -/
theorem last_piece_is_closed {ι : Type} {piece : α → ι} {last : ι}
    (others : ∀ j, j ≠ last → Closed G piece j) : Closed G piece last := by
  intro x y e hx
  apply Classical.byContradiction
  intro hy
  exact hy ((others _ hy y x e.symm rfl).symm.trans hx)

/-- Once every piece is closed and connected in itself, the pieces are the
islands. -/
theorem closed_pieces_are_islands {ι : Type} {piece : α → ι}
    (closed : ∀ j, Closed G piece j) (whole : ∀ x y, piece x = piece y → Conn G x y) :
    Conn G a b ↔ piece a = piece b := by
  refine ⟨fun h => ?_, whole a b⟩
  induction h with
  | refl => rfl
  | step e _ ih => exact (closed _ _ _ e rfl).symm.trans ih

/-- The smallest of several pieces is at most half of what the tree was, so its
edges may move up a level, as after a single cut. -/
theorem smallest_piece_fits {i s t rest n : Nat} (h : 2 ^ i * (s + t + rest) ≤ n)
    (hs : s ≤ t) : 2 ^ (i + 1) * s ≤ n :=
  smaller_half_fits (Nat.le_trans (Nat.mul_le_mul_left _ (by omega)) h) hs

/-- The walk of the piece around `p` when the edges in `dead` are gone. -/
def Below.keep (dead : α → α → Bool) (p : α) : Below α → List (Entry α)
  | .none => []
  | .cons v kids rest =>
    if dead p v then rest.keep dead p
    else .arc p v :: .vertex v :: kids.keep dead v ++ .arc v p :: rest.keep dead p

/-- The walks of all other pieces, each with the vertex where it starts. -/
def Below.shed (dead : α → α → Bool) (p : α) : Below α → List (α × List (Entry α))
  | .none => []
  | .cons v kids rest =>
    (if dead p v then [(v, .vertex v :: kids.keep dead v)] else []) ++
      kids.shed dead v ++ rest.shed dead p

theorem keep_is_tour (dead : α → α → Bool) (p : α) (t : Below α) :
    Goes p (t.keep dead p) p := by
  induction t generalizing p with
  | none => rfl
  | cons v kids rest ih1 ih2 =>
    unfold Below.keep
    split
    · exact ih2 p
    · exact ⟨rfl, rfl, goes_append.2 ⟨v, ih1 v, rfl, ih2 p⟩⟩

/-- Reading the walk once cuts any number of edges: it falls apart into the walks
of the pieces, each a round trip. -/
theorem shed_are_tours (dead : α → α → Bool) (p : α) (t : Below α) :
    ∀ w ∈ t.shed dead p, Goes w.1 w.2 w.1 := by
  induction t generalizing p with
  | none => simp [Below.shed]
  | cons v kids rest ih1 ih2 =>
    intro w hw
    simp only [Below.shed, List.mem_append] at hw
    rcases hw with (hw | hw) | hw
    · split at hw
      · simp only [List.mem_singleton] at hw
        subst hw
        exact ⟨rfl, keep_is_tour dead v kids⟩
      · simp at hw
    · exact ih1 v w hw
    · exact ih2 p w hw

/-! ## Blocks

A walk is kept in a B-tree: a leaf holds entries, and a block of height `h + 1`
holds blocks of height `h`. -/

def Block (ε : Type) : Nat → Type
  | 0 => List ε
  | h + 1 => List (Block ε h)

def Block.flatten {ε : Type} : (h : Nat) → Block ε h → List ε
  | 0, entries => entries
  | h + 1, kids => List.flatMap (Block.flatten h) kids

/-- Any total, added up block by block. -/
def Block.total {ε : Type} (f : ε → Int) : (h : Nat) → Block ε h → Int
  | 0, entries => (List.map f entries).sum
  | h + 1, kids => (List.map (Block.total f h) kids).sum

theorem sum_append (xs ys : List Int) : (xs ++ ys).sum = xs.sum + ys.sum := by
  induction xs with
  | nil => simp
  | cons x xs ih => simp [ih, Int.add_assoc]

/-- The total at the root is that of the whole walk, however it is divided. So
blocks may be split, merged and evened out freely, and one look at the root
answers for the island. -/
theorem total_is_of_walk {ε : Type} (f : ε → Int) :
    ∀ (h : Nat) (b : Block ε h), b.total f h = (List.map f (b.flatten h)).sum
  | 0, _ => rfl
  | h + 1, kids => by
    induction kids with
    | nil => rfl
    | cons k ks ih =>
      have := total_is_of_walk f h k
      simp only [Block.total, Block.flatten, List.map_cons, List.sum_cons, List.flatMap_cons,
        List.map_append, sum_append] at *
      rw [this, ih]

/-- Dividing a block in two divides the walk at the same point. Read backward,
this is merging two neighbors; twice, evening them out. -/
theorem halve_flatten {ε : Type} (h : Nat) (a b : List (Block ε h)) :
    Block.flatten (h + 1) (a ++ b) = Block.flatten (h + 1) a ++ Block.flatten (h + 1) b :=
  List.flatMap_append

/-- What moves out of a block can be subtracted instead of adding up the rest. -/
theorem total_of_rest {ε : Type} (f : ε → Int) (h : Nat) (a b : List (Block ε h)) :
    Block.total f (h + 1) a = Block.total f (h + 1) (a ++ b) - Block.total f (h + 1) b := by
  simp only [Block.total, List.map_append, sum_append]
  omega

/-- Every leaf holds at least `m` entries and every other block at least `k`. -/
def Block.Full {ε : Type} (m k : Nat) : (h : Nat) → Block ε h → Prop
  | 0, entries => m ≤ List.length entries
  | h + 1, kids => k ≤ List.length kids ∧ ∀ b ∈ (show List (Block ε h) from kids), Block.Full m k h b

theorem full_is_large {ε : Type} {m k : Nat} :
    ∀ {h : Nat} {b : Block ε h}, b.Full m k h → m * k ^ h ≤ (b.flatten h).length
  | 0, _, full => by simpa [Block.flatten, Block.Full] using full
  | h + 1, kids, ⟨many, full⟩ => by
    have each : ∀ ks : List (Block ε h), (∀ b ∈ ks, Block.Full m k h b) →
        List.length ks * (m * k ^ h) ≤ (Block.flatten (h + 1) ks).length := by
      intro ks
      induction ks with
      | nil => simp
      | cons b ks ih =>
        intro full
        have h1 := full_is_large (full b (.head _))
        have h2 := ih fun b m => full b (.tail _ m)
        simp only [Block.flatten, List.flatMap_cons, List.length_append, List.length_cons,
          Nat.succ_mul] at *
        omega
    calc m * k ^ (h + 1) = k * (m * k ^ h) := by
          rw [Nat.pow_succ, ← Nat.mul_assoc, Nat.mul_comm]
      _ ≤ List.length kids * (m * k ^ h) := Nat.mul_le_mul_right _ many
      _ ≤ _ := each kids full

/-- So trees are shallow. Below a root with two blocks or more, each at least a
quarter full, a tree of height `h + 1` holds `2 * 16 * 8 ^ h` entries or more. A
million things make about three million entries, and so height 6 at the very
most; a billion, height 9. -/
theorem trees_are_shallow {ε : Type} {h : Nat} {kids : List (Block ε h)}
    (two : 2 ≤ kids.length) (full : ∀ b ∈ kids, Block.Full 16 8 h b) :
    2 * (16 * 8 ^ h) ≤ (Block.flatten (h + 1) kids).length := by
  match kids, two with
  | a :: b :: rest, _ =>
    have ha := full_is_large (full a (.head _))
    have hb := full_is_large (full b (.tail _ (.head _)))
    simp only [Block.flatten, List.flatMap_cons, List.length_append] at *
    omega

example : 3000000 < 2 * (16 * 8 ^ 6) := by decide
example : 3000000000 < 2 * (16 * 8 ^ 9) := by decide

/-! ## Links that expire -/

/-- When each link stops being alive. Zero for a link that does not exist. -/
abbrev Deadlines (α : Type) := α → α → Nat

def live (d : Deadlines α) (now : Nat) : Links α := fun a b => now < d a b

/-- A renewal never moves a deadline closer. -/
def renew [DecidableEq α] (d : Deadlines α) (u v : α) (t : Nat) : Deadlines α :=
  fun a b => if a = u ∧ b = v then max (d a b) t else d a b

/-- Renewing a live link leaves the live links as they are, so a heartbeat only
updates one number and never touches the graph. -/
theorem renew_keeps_islands [DecidableEq α] {d : Deadlines α} {now t : Nat}
    (h : live d now u v) : live (renew d u v t) now = live d now := by
  funext a b
  unfold live renew at *
  split
  · next e => obtain ⟨rfl, rfl⟩ := e; apply propext; omega
  · rfl

/-- Renewals may arrive in any order. -/
theorem renew_comm [DecidableEq α] (d : Deadlines α) (u v u' v' : α) (s t : Nat) :
    renew (renew d u v s) u' v' t = renew (renew d u' v' t) u v s := by
  funext a b
  unfold renew
  split <;> split <;> omega

/-- And any number of times. -/
theorem renew_idem [DecidableEq α] (d : Deadlines α) (u v : α) (t : Nat) :
    renew (renew d u v t) u v t = renew d u v t := by
  funext a b
  unfold renew
  split <;> omega

/-- A timer for a link, due at some time. -/
abbrev Timer (α : Type) := Nat × α

/-- Every link that will expire has a timer due no later than its deadline. -/
def Covered {β : Type} (d : β → Nat) (alive : β → Prop) (timers : List (Timer β)) : Prop :=
  ∀ l, alive l → ∃ due, (due, l) ∈ timers ∧ due ≤ d l

/-- Renewals keep that true without touching the timers. -/
theorem covered_after_renewal {β : Type} {d d' : β → Nat} {alive : β → Prop}
    {timers : List (Timer β)} (h : Covered d alive timers) (later : ∀ l, d l ≤ d' l) :
    Covered d' alive timers := fun l hl =>
  let ⟨due, m, k⟩ := h l hl
  ⟨due, m, Nat.le_trans k (later l)⟩

/-- What advancing the clock does to the timers: those that are due go, and come
back at the real deadline if the link was renewed. -/
def sweep {β : Type} (d : β → Nat) (now : Nat) (timers : List (Timer β)) : List (Timer β) :=
  timers.filterMap fun t =>
    if now < t.1 then some t else if now < d t.2 then some (d t.2, t.2) else none

/-- Looking only at due timers finds every link whose time has come, and the
timers still cover every link that remains. -/
theorem sweep_is_exact {β : Type} {d : β → Nat} {alive : β → Prop}
    {timers : List (Timer β)} {now : Nat} (h : Covered d alive timers) :
    (∀ l, alive l → d l ≤ now → ∃ due, (due, l) ∈ timers ∧ due ≤ now) ∧
      Covered d (fun l => alive l ∧ now < d l) (sweep d now timers) := by
  constructor
  · intro l hl hd
    obtain ⟨due, m, k⟩ := h l hl
    exact ⟨due, m, Nat.le_trans k hd⟩
  · rintro l ⟨hl, hd⟩
    obtain ⟨due, m, k⟩ := h l hl
    by_cases c : now < due
    · exact ⟨due, List.mem_filterMap.2 ⟨_, m, by simp [c]⟩, k⟩
    · exact ⟨d l, List.mem_filterMap.2 ⟨_, m, by simp [c, hd]⟩, Nat.le_refl _⟩

/-- Timers wait in slots `width` wide. Opening every slot whose start has come
misses no timer that is due, so timers need no order within a slot. -/
theorem wheel_misses_nothing {due now width : Nat} (h : due ≤ now) :
    due / width * width ≤ now :=
  Nat.le_trans (Nat.div_mul_le_self due width) h

/-- And a timer in a slot that has not started is not due. -/
theorem wheel_opens_in_time {due now width : Nat} (h : now < due / width * width) :
    now < due :=
  Nat.lt_of_lt_of_le h (Nat.div_mul_le_self due width)

/-- A timer need not say when it rings, only which link it is for. It waits where
the deadline was when it was set. Renewals only move that later, so the slot has
started by the time the link is due, whatever its deadline is by then. -/
theorem slot_comes_first {set due now width : Nat} (renewed : set ≤ due) (h : due ≤ now) :
    set / width * width ≤ now :=
  wheel_misses_nothing (Nat.le_trans renewed h)

/-! ## One record per link

A link is a spare of some level, or part of the rest: the tree edges, and those
that connect nothing because of a hub. Each thing has one list for each of these.
-/

/-- The links at `v` of one kind. -/
def listed {ι κ : Type} [DecidableEq κ] (touches : ι → α → Bool) (kind : ι → κ)
    (links : List ι) (v : α) (k : κ) : List ι :=
  links.filter fun l => touches l v && kind l == k

/-- The lists together hold each link at `v`, and no two hold the same one. So
there is no need for another list of all links, and room for one list per end of
each link is enough. -/
theorem lists_cover_links {ι κ : Type} [DecidableEq κ] {touches : ι → α → Bool} {kind : ι → κ}
    {links : List ι} {v : α} {l : ι} :
    ((l ∈ links ∧ touches l v = true) ↔ ∃ k, l ∈ listed touches kind links v k) ∧
      ∀ j k, l ∈ listed touches kind links v j → l ∈ listed touches kind links v k → j = k := by
  simp only [listed, List.mem_filter, Bool.and_eq_true, beq_iff_eq]
  constructor
  · constructor
    · rintro ⟨m, t⟩
      exact ⟨kind l, m, t, rfl⟩
    · rintro ⟨_, m, t, _⟩
      exact ⟨m, t⟩
  · rintro j k ⟨_, _, rfl⟩ ⟨_, _, rfl⟩
    rfl

/-! ## Everything nearby -/

/-- `Walk G v n x`: `n` links lead from `v` to `x`. -/
inductive Walk (G : Links α) (v : α) : Nat → α → Prop
  | start : Walk G v 0 v
  | step {n x y} : Walk G v n x → G x y → Walk G v (n + 1) y

mutual
/-- What the search finds in round `k`: whatever is linked to something from the
round before, and has not been seen. -/
def Round (G : Links α) (v : α) : Nat → α → Prop
  | 0 => fun x => x = v
  | k + 1 => fun y => (∃ x, Round G v k x ∧ G x y) ∧ ¬ Seen G v k y
/-- What it has seen by the end of round `k`. -/
def Seen (G : Links α) (v : α) : Nat → α → Prop
  | 0 => fun x => x = v
  | k + 1 => fun y => Seen G v k y ∨ Round G v (k + 1) y
end

/-- Round `k` finds exactly the things that are `k` links away and no fewer, so
the search has everything within `k` steps, each at its right distance, although
it follows the links of each thing only once. -/
theorem near_is_exact {v : α} (k : Nat) :
    (∀ y, Round G v k y ↔ Walk G v k y ∧ ∀ n, n < k → ¬ Walk G v n y) ∧
      (∀ y, Seen G v k y ↔ ∃ n, n ≤ k ∧ Walk G v n y) := by
  induction k with
  | zero =>
    have zero : ∀ y, Walk G v 0 y ↔ y = v := fun y =>
      ⟨fun h => by cases h; rfl, fun h => h ▸ .start⟩
    constructor
    · intro y
      simp [Round, zero]
    · intro y
      simp [Seen, zero]
  | succ k ih =>
    have round : ∀ y, Round G v (k + 1) y ↔
        Walk G v (k + 1) y ∧ ∀ n, n < k + 1 → ¬ Walk G v n y := by
      intro y
      rw [Round]
      show (_ ∧ ¬ Seen G v k y) ↔ _
      rw [ih.2 y]
      constructor
      · rintro ⟨⟨x, hx, g⟩, new⟩
        exact ⟨.step ((ih.1 x).1 hx).1 g, fun n hn w => new ⟨n, Nat.le_of_lt_succ hn, w⟩⟩
      · rintro ⟨w, short⟩
        refine ⟨?_, fun ⟨n, hn, w'⟩ => short n (Nat.lt_succ_of_le hn) w'⟩
        cases w with
        | step w g =>
          exact ⟨_, (ih.1 _).2 ⟨w, fun n hn w' => short (n + 1) (Nat.succ_lt_succ hn) (.step w' g)⟩, g⟩
    refine ⟨round, fun y => ?_⟩
    rw [Seen]
    show (Seen G v k y ∨ Round G v (k + 1) y) ↔ _
    rw [ih.2 y, round y]
    constructor
    · rintro (⟨n, hn, w⟩ | ⟨w, _⟩)
      · exact ⟨n, Nat.le_succ_of_le hn, w⟩
      · exact ⟨k + 1, Nat.le_refl _, w⟩
    · rintro ⟨n, hn, w⟩
      by_cases c : ∃ m, m ≤ k ∧ Walk G v m y
      · exact .inl c
      · have : n = k + 1 := by
          refine Nat.le_antisymm hn (Nat.lt_of_not_le fun h => c ⟨n, h, w⟩)
        exact .inr ⟨this ▸ w, fun m hm w' => c ⟨m, Nat.le_of_lt_succ hm, w'⟩⟩

/-- A round without finds ends the search. -/
theorem near_can_stop {v : α} {k : Nat} (h : ∀ x, ¬ Round G v k x) (y : α) :
    ¬ Round G v (k + 1) y := by
  rw [Round]
  exact fun ⟨⟨x, hx, _⟩, _⟩ => h x hx

/-! ## Savings -/

/-- What is left after some updates. Each adds `deposit`, and may then spend as
much as there is. -/
def saved (deposit : Nat) : List Nat → Nat
  | [] => 0
  | spend :: earlier => saved deposit earlier + deposit - spend

/-- No update spends more than there is. -/
def Allowed (deposit : Nat) : List Nat → Prop
  | [] => True
  | spend :: earlier => spend ≤ saved deposit earlier + deposit ∧ Allowed deposit earlier

/-- A removal may look at many spares at once, but only with work that earlier
updates left unused. So however the updates are chosen, all long looks together
cost at most `deposit` spares per update, and the amortized bound stands. -/
theorem never_overdrawn {deposit : Nat} {spends : List Nat} (h : Allowed deposit spends) :
    spends.sum + saved deposit spends = deposit * spends.length := by
  induction spends with
  | nil => rfl
  | cons s earlier ih =>
    have := ih h.2
    have := h.1
    simp only [List.sum_cons, List.length_cons, saved, Nat.mul_succ]
    omega

/-! ## Hubs -/

/-- A vertex becomes a hub above `limit` links and stops at `limit / 2`. One
update changes its link count by at most one, so more than `limit / 2` updates
lie between the two, and they share the cost of taking out or putting back at
most `limit + 1` links: two or three each. -/
theorem hub_flips_are_paid_for {deg : Nat → Nat} {limit k : Nat}
    (slow : ∀ i, deg i ≤ deg (i + 1) + 1) (start : limit < deg 0)
    (stop : deg k ≤ limit / 2) : limit / 2 < k := by
  have h : ∀ i, deg 0 ≤ deg i + i := by
    intro i
    induction i with
    | zero => omega
    | succ i ih => have := slow i; omega
  have := h k
  omega

/-! ## Forgetting -/

/-- A thing without links is an island of its own, so forgetting it changes
nothing for anyone else. -/
theorem alone_connects_nothing (alone : ∀ x, ¬ G v x ∧ ¬ G x v) :
    Conn G v b ↔ v = b := by
  constructor
  · intro h
    cases h with
    | refl => rfl
    | step e _ => exact absurd e (by simp [alone])
  · rintro rfl
    exact .refl _

/-! ## Followers

A log is a list of entries. A server that starts to lead first writes a mark
that nobody has used before: the start of its branch. -/

/-- Replaying the start of a log and then the rest is replaying all of it, so a
follower that catches up ends where its leader is. -/
theorem catch_up {σ β : Type} (apply : σ → β → σ) (s : σ) (xs ys : List β) :
    (xs ++ ys).foldl apply s = ys.foldl apply (xs.foldl apply s) :=
  List.foldl_append

inductive Rec (α : Type)
  | op (x : α)
  | lead (branch : Nat)

/-- The branch that a log ends on. -/
def branch (xs : List (Rec α)) : Option Nat :=
  xs.foldl (fun b r => match r with | .lead n => some n | .op _ => b) none

theorem branch_op (xs : List (Rec α)) (x : α) : branch (xs ++ [.op x]) = branch xs := by
  simp [branch]

theorem branch_lead (xs : List (Rec α)) (b : Nat) : branch (xs ++ [.lead b]) = some b := by
  simp [branch]

def upd {β : Type} (f : Nat → β) (i : Nat) (v : β) : Nat → β := fun j => if j = i then v else f j

/-- Every server's log, and which branch it is writing, if any. `whole b` is all
that the leader of branch `b` ever had; no server knows it. -/
structure World (α : Type) where
  log : Nat → List (Rec α)
  whole : Nat → List (Rec α)
  leads : Nat → Option Nat

/-- What can happen. -/
inductive Step : World α → World α → Prop
  /-- A leader writes. -/
  | write (w : World α) (s b : Nat) (x : α) : w.leads s = some b →
      Step w { w with
        log := upd w.log s (w.log s ++ [.op x])
        whole := upd w.whole b (w.log s ++ [.op x]) }
  /-- Any server starts to lead, on an unused branch. -/
  | lead (w : World α) (s b : Nat) : w.whole b = [] →
      Step w {
        log := upd w.log s (w.log s ++ [.lead b])
        whole := upd w.whole b (w.log s ++ [.lead b])
        leads := upd w.leads s (some b) }
  /-- `t` ends up with the start of the log of `s` and does not lead. With
  `s = t`, a crash that loses the end of the log. -/
  | keep (w : World α) (s t : Nat) (xs : List (Rec α)) : xs <+: w.log s →
      Step w { w with log := upd w.log t xs, leads := upd w.leads t none }

inductive Reach : World α → Prop
  | start : Reach ⟨fun _ => [], fun _ => [], fun _ => none⟩
  | step {w w' : World α} : Reach w → Step w w' → Reach w'

structure Sound (w : World α) : Prop where
  start : ∀ s xs b, xs <+: w.log s → branch xs = some b → xs <+: w.whole b
  leader : ∀ s b, w.leads s = some b → w.log s = w.whole b ∧ branch (w.log s) = some b
  alone : ∀ s t b, w.leads s = some b → w.leads t = some b → s = t

theorem branch_ne_nil {xs : List (Rec α)} {b : Nat} (h : branch xs = some b) : xs ≠ [] := by
  intro e; subst e; simp [branch] at h

theorem sound {w : World α} (h : Reach w) : Sound w := by
  induction h with
  | start =>
    refine ⟨fun s xs b p e => ?_, by simp, by simp⟩
    exact absurd (List.prefix_nil.1 p) (branch_ne_nil e)
  | @step w _ _ st ih =>
    cases st with
    | write s b x hs =>
      have ⟨hl, hb⟩ := ih.leader s b hs
      refine ⟨fun u xs c p e => ?_, fun u c hu => ?_, ih.alone⟩
      · -- Whatever was the start of the branch still is.
        have old : ∀ v, xs <+: w.log v → xs <+: upd w.whole b (w.log s ++ [.op x]) c := fun v q => by
          have := ih.start v xs c q e
          unfold upd
          split
          · next h => subst h; rw [hl]; exact this.trans (List.prefix_append _ _)
          · exact this
        by_cases hu : u = s
        · subst hu
          simp only [upd, if_true] at p
          rcases List.prefix_concat_iff.1 p with h | h
          · subst h
            rw [branch_op, hb] at e
            cases e
            simp [upd]
          · exact old u h
        · simp only [upd, if_neg hu] at p
          exact old u p
      · by_cases h : u = s
        · subst h
          have : c = b := by simpa [hs] using hu.symm
          subst this
          simp [upd, branch_op, hb]
        · have : c ≠ b := fun e => h (ih.alone u s b (e ▸ hu) hs)
          simpa [upd, h, this] using ih.leader u c hu
    | lead s b fresh =>
      have unused : ∀ u c, w.leads u = some c → c ≠ b := fun u c hu e => by
        have ⟨h1, h2⟩ := ih.leader u c hu
        exact branch_ne_nil h2 (by rw [h1, e, fresh])
      refine ⟨fun u xs c p e => ?_, fun u c hu => ?_, fun u t c hu ht => ?_⟩
      · have old : ∀ v, xs <+: w.log v → xs <+: upd w.whole b (w.log s ++ [.lead b]) c := fun v q => by
          have := ih.start v xs c q e
          unfold upd
          split
          · next h =>
            subst h; rw [fresh] at this
            exact absurd (List.prefix_nil.1 this) (branch_ne_nil e)
          · exact this
        by_cases hu : u = s
        · subst hu
          simp only [upd, if_true] at p
          rcases List.prefix_concat_iff.1 p with h | h
          · subst h
            rw [branch_lead] at e
            cases e
            simp [upd]
          · exact old u h
        · simp only [upd, if_neg hu] at p
          exact old u p
      · by_cases h : u = s
        · subst h
          have : b = c := by simpa [upd] using hu
          subst this
          simp [upd, branch_lead]
        · have hu : w.leads u = some c := by simpa [upd, h] using hu
          simpa [upd, h, unused u c hu] using ih.leader u c hu
      · by_cases h : u = s <;> by_cases k : t = s
        · rw [h, k]
        · simp [upd, h] at hu; simp [upd, k] at ht
          exact absurd hu.symm (unused t c ht)
        · simp [upd, h] at hu; simp [upd, k] at ht
          exact absurd ht.symm (unused u c hu)
        · simp [upd, h] at hu; simp [upd, k] at ht
          exact ih.alone u t c hu ht
    | keep s t xs hx =>
      refine ⟨fun u ys c p e => ?_, fun u c hu => ?_, fun u v c hu hv => ?_⟩
      · by_cases h : u = t
        · simp only [upd, h, if_true] at p
          exact ih.start s ys c (p.trans hx) e
        · simp only [upd, if_neg h] at p
          exact ih.start u ys c p e
      · by_cases h : u = t
        · simp [upd, h] at hu
        · simp [upd, h] at hu
          simpa [upd, h] using ih.leader u c hu
      · by_cases h : u = t
        · simp [upd, h] at hu
        · by_cases k : v = t
          · simp [upd, k] at hv
          · simp [upd, h] at hu; simp [upd, k] at hv
            exact ih.alone u v c hu hv

/-- If `ys` is the start of one server's log and `zs` of another's, and they end
on the same branch, the shorter is the start of the longer. Crashes, lost
endings, promotions and copies in any order cannot break this. -/
theorem agree {w : World α} (h : Reach w) {s t b : Nat} {ys zs : List (Rec α)}
    (hy : ys <+: w.log s) (hz : zs <+: w.log t) (by' : branch ys = some b)
    (bz : branch zs = some b) (le : zs.length ≤ ys.length) : zs <+: ys :=
  List.prefix_of_prefix_length_le
    ((sound h).start t zs b hz bz) ((sound h).start s ys b hy by') le

/-- The check a leader makes. It finds the follower's branch in its own log. If
the follower's log is no longer than up to where that branch ends, `ys`, it is
the start of the leader's log, and sending the rest is enough. -/
theorem continue_is_safe {w : World α} (h : Reach w) {leader follower b : Nat}
    {ys : List (Rec α)} (hy : ys <+: w.log leader) (by' : branch ys = some b)
    (bf : branch (w.log follower) = some b)
    (le : (w.log follower).length ≤ ys.length) : w.log follower <+: w.log leader :=
  (agree h hy (List.prefix_refl _) by' bf le).trans hy

/-- How many times somebody started to lead. -/
def sessions (xs : List (Rec α)) : Nat :=
  xs.countP fun r => match r with | .lead _ => true | .op _ => false

/-- If `n` followers saved a change and fewer than `n` are missing, one of those
present has it. -/
theorem someone_has_it {β : Type} (has : β → Bool) {present absent : List β} {n : Nat}
    (saved : n ≤ (present ++ absent).countP has) (few : absent.length < n) :
    ∃ f ∈ present, has f := by
  rw [List.countP_append] at saved
  have := List.countP_le_length (p := has) (l := absent)
  exact List.countP_pos_iff.1 (by omega)

/-- Failover picks `best`, the follower with the most sessions and, among those,
the longest log. Then a confirmed change is not lost: if a follower `f` has
everything up to it, `c`, so has `best`. `h` says that whoever is not simply
behind the old leader's log `l` is left over from an earlier session. -/
theorem confirmed_survives {l c f best : List (Rec α)} {present : List (List (Rec α))}
    (hf : f <+: l) (has : c <+: f) (hb : best ∈ present)
    (h : ∀ g ∈ present, g <+: l ∨ sessions g < sessions f)
    (most : sessions f < sessions best ∨
      sessions f = sessions best ∧ f.length ≤ best.length) : c <+: best := by
  have bl : best <+: l := (h best hb).resolve_right (by omega)
  refine has.trans (List.prefix_of_prefix_length_le hf bl ?_)
  rcases Nat.le_total f.length best.length with le | le
  · exact le
  · have := (List.prefix_of_prefix_length_le bl hf le).sublist.countP_le
      (p := fun r : Rec α => match r with | .lead _ => true | .op _ => false)
    change sessions best ≤ sessions f at this
    omega

/-! ## Slices

A mass expiry is done a slice at a time, so that others get a turn. -/

/-- `G` without a set of links. -/
def without (G D : Links α) : Links α := fun a b => G a b ∧ ¬ D a b

/-- Slices come to the same as one removal, however the links are divided. -/
theorem slices_agree {D E : Links α} :
    Conn (without (without G D) E) a b ↔ Conn (without G fun x y => D x y ∨ E x y) a b :=
  ⟨Conn.mono fun _ _ h => ⟨h.1.1, fun k => k.elim h.1.2 h.2⟩,
    Conn.mono fun _ _ h => ⟨⟨h.1, fun k => h.2 (.inl k)⟩, fun k => h.2 (.inr k)⟩⟩

/-- Between slices, nothing is connected that was not before, and nothing that
belongs together in the end is apart. -/
theorem slices_stay_between {D E : Links α} :
    (Conn (without G fun x y => D x y ∨ E x y) a b → Conn (without G D) a b) ∧
      (Conn (without G D) a b → Conn G a b) :=
  ⟨Conn.mono fun _ _ h => ⟨h.1, fun k => h.2 (.inl k)⟩, Conn.mono fun _ _ h => h.1⟩

/-! ## Shards

Each shard keeps its own links and their deadlines. It tells the coordinator only
which links make up its spanning forest. -/


/-- If every shard sends links with the same islands as all of its own, such as
a spanning forest, the coordinator gets the islands of the whole. -/
theorem merge_forests {ι : Type} {F G : ι → Links α}
    (h : ∀ i a b, Conn (F i) a b ↔ Conn (G i) a b) :
    Conn (fun a b => ∃ i, F i a b) a b ↔ Conn (fun a b => ∃ i, G i a b) a b := by
  constructor
  · exact Conn.lift fun x y ⟨i, e⟩ => ((h i x y).1 (.link e)).mono fun _ _ e => ⟨i, e⟩
  · exact Conn.lift fun x y ⟨i, e⟩ => ((h i x y).2 (.link e)).mono fun _ _ e => ⟨i, e⟩

/-- The union of two sets of links. -/
def both (F G : Links α) : Links α := fun a b => F a b ∨ G a b

/-- When a shard comes back, its forest may consist of other links, though it has
the same islands. If the new links are added before the old ones go, no island of
the whole changes at any time. `R` is what the other shards sent. -/
theorem swap_is_invisible {F F' R : Links α} (same : ∀ a b, Conn F a b ↔ Conn F' a b) :
    (Conn (both (both F F') R) a b ↔ Conn (both F R) a b) ∧
      (Conn (both F' R) a b ↔ Conn (both F R) a b) := by
  have left : ∀ {F : Links α} {x y}, Conn F x y → Conn (both F R) x y :=
    fun h => h.mono fun _ _ e => .inl e
  have right : ∀ {F : Links α} {x y}, R x y → Conn (both F R) x y := fun e => .link (.inr e)
  refine ⟨⟨Conn.lift ?_, Conn.mono fun _ _ e => e.elim (.inl ∘ .inl) .inr⟩,
    ⟨Conn.lift ?_, Conn.lift ?_⟩⟩
  · rintro x y ((e | e) | e)
    · exact .link (.inl e)
    · exact left ((same x y).2 (.link e))
    · exact right e
  · rintro x y (e | e)
    · exact left ((same x y).2 (.link e))
    · exact right e
  · rintro x y (e | e)
    · exact left ((same x y).1 (.link e))
    · exact right e

/-- A mended break: the shard drops one link and adds another in a single step,
and the coordinator's islands stay as they are. -/
theorem mending_stays_local {F F' R : Links α} (same : ∀ a b, Conn F a b ↔ Conn F' a b) :
    Conn (both F' R) a b ↔ Conn (both F R) a b :=
  (swap_is_invisible same).2

/-- Several shards may hold the same link. The coordinator keeps it for as long as
one of them claims it, which is the union of their forests. -/
theorem kept_while_claimed {ι : Type} {F : ι → Links α} {i : ι} {x y : α} :
    (∃ j, j ≠ i ∧ F j x y) ∨ F i x y ↔ ∃ j, F j x y := by
  constructor
  · rintro (⟨j, _, h⟩ | h)
    · exact ⟨j, h⟩
    · exact ⟨i, h⟩
  · rintro ⟨j, h⟩
    by_cases e : j = i
    · subst e; exact .inr h
    · exact .inl ⟨j, e, h⟩

/-! ## Handles

A program may keep a thing's number to skip looking up its name. Numbers are used
again, so a handle also holds how often its number had been freed. -/

/-- What happens to one number. -/
inductive Use
  | taken
  | freed

def freed : List Use → Nat
  | [] => 0
  | .taken :: rest => freed rest
  | .freed :: rest => freed rest + 1

theorem freed_append (xs ys : List Use) : freed (xs ++ ys) = freed xs + freed ys := by
  induction xs with
  | nil => simp [freed]
  | cons x xs ih => cases x <;> simp [freed, ih] <;> omega

/-- If the count is still the same, the number was not freed in between, so it
still belongs to the same thing. -/
theorem handle_is_current {before since : List Use}
    (same : freed (before ++ since) = freed before) : .freed ∉ since := by
  rw [freed_append] at same
  have none : freed since = 0 := by omega
  clear same
  induction since with
  | nil => simp
  | cons x xs ih =>
    cases x with
    | taken => simpa using ih (by simpa [freed] using none)
    | freed => simp [freed] at none

/-- When the edges of a tree that are at level `i` move up, every edge of the tree is
at level `i + 1` or higher. So the forest above holds this very tree, which can be
copied whole. -/
theorem raised_tree_is_whole {ι : Type} (level : ι → Nat) (i : Nat) (e : ι) :
    i ≤ level e ↔ i + 1 ≤ (if level e = i then i + 1 else level e) ∧ i ≤ level e := by
  split <;> omega

/-! ## When to search in full -/

/-- Goes through long looks, each with what it cost and the price of a full search in
its place. The search follows once the looks that no search has made up for have cost
as much. Gives what is still owed, and the total price of all searches. -/
def rent : List (Nat × Nat) → Nat × Nat
  | [] => (0, 0)
  | (look, price) :: earlier =>
    let (owed, paid) := rent earlier
    if price ≤ owed + look then (owed + look - price, paid + price) else (owed + look, paid)

/-- All searches together cost no more than all looks together. -/
theorem searches_are_paid_for (looks : List (Nat × Nat)) :
    (rent looks).1 + (rent looks).2 = (looks.map Prod.fst).sum := by
  induction looks with
  | nil => simp [rent]
  | cons look earlier ih =>
    simp only [rent, List.map_cons, List.sum_cons]
    split <;> simp only <;> omega

/-- If the same long look is needed again and again, then before long a search puts an
end to it: what is owed never exceeds the highest price. -/
theorem looks_come_to_an_end {most : Nat} (looks : List (Nat × Nat))
    (h : ∀ l, l ∈ looks → l.1 ≤ l.2 ∧ l.2 ≤ most) : (rent looks).1 ≤ most := by
  induction looks with
  | nil => simp [rent]
  | cons look earlier ih =>
    have ih := ih fun l hl => h l (.tail _ hl)
    have b := h look (.head _)
    simp only [rent]
    split <;> simp only <;> omega

/-! ## Transactions -/

/-- A condition on a new link is about the island that would result. It has the
members of both islands, each once, so its size and totals are sums that are known
before anything changes. -/
theorem guard_is_exact {xs ys : List α} (hx : ∀ x, x ∈ xs ↔ Conn G u x)
    (hy : ∀ x, x ∈ ys ↔ Conn G v x) (apart : ¬ Conn G u v) (count : α → Int) :
    (∀ x, x ∈ xs ++ ys ↔ Conn (add G u v) u x) ∧ (∀ x, x ∈ xs → x ∉ ys) ∧
      ((xs ++ ys).map count).sum = (xs.map count).sum + (ys.map count).sum := by
  refine ⟨fun x => ?_, fun x p q => ?_, by simp⟩
  · rw [List.mem_append, hx, hy, add_across]
    constructor
    · rintro (h | h)
      · exact .inl h
      · exact .inr (.inl ⟨.refl u, h⟩)
    · rintro (h | ⟨_, h⟩ | ⟨h, _⟩)
      · exact .inl h
      · exact .inr h
      · exact absurd h apart
  · exact apart (((hx x).1 p).trans ((hy x).1 q).symm)

/-- However many links come or go at once, an island without an end of any of them
stays the same. So it is enough to note the names of the islands of the ends. -/
theorem untouched_islands_stay {G H : Links α} {T : α → Prop}
    (rest : ∀ x y, (G x y ↔ H x y) ∨ (T x ∧ T y)) (far : ∀ t, T t → ¬ Conn G a t) :
    Conn H a b ↔ Conn G a b := by
  constructor
  · intro h
    refine no_way_out (G := H) (S := fun x => Conn G a x) (fun x y e => ?_) (.refl a) h
    rcases rest x y with same | ⟨tx, ty⟩
    · have e := Conn.link (same.2 e)
      exact ⟨fun p => p.trans e, fun p => p.trans e.symm⟩
    · exact ⟨fun p => absurd p (far x tx), fun p => absurd p (far y ty)⟩
  · intro h
    refine (no_way_out (G := G) (S := fun x => Conn G a x ∧ Conn H a x) (fun x y e => ?_)
      ⟨.refl a, .refl a⟩ h).2
    have g := Conn.link e
    rcases rest x y with same | ⟨tx, ty⟩
    · have k := Conn.link (same.1 e)
      exact ⟨fun p => ⟨p.1.trans g, p.2.trans k⟩, fun p => ⟨p.1.trans g.symm, p.2.trans k.symm⟩⟩
    · exact ⟨fun p => absurd p.1 (far x tx), fun p => absurd p.1 (far y ty)⟩

/-- A step gives the next state, and notes how to go back. -/
abbrev Act (σ : Type) := σ → σ × (σ → σ)

/-- Takes steps, and puts what it notes on top of `journal`. -/
def act {σ : Type} : List (Act σ) → σ → List (σ → σ) → σ × List (σ → σ)
  | [], s, journal => (s, journal)
  | f :: fs, s, journal => act fs (f s).1 ((f s).2 :: journal)

/-- Goes back over the latest `n` steps of a journal. -/
def undo {σ : Type} : Nat → List (σ → σ) → σ → σ
  | n + 1, back :: journal, s => undo n journal (back s)
  | _, _, s => s

/-- Going back over the steps in reverse order gives a state that nobody can tell
from the first one, if that is true of each step. The trees may look different, so
states are compared by what they answer. Older notes stay as they are, so this also
holds for a part of a transaction. -/
theorem undo_restores {σ : Type} {same : σ → σ → Prop} (refl : ∀ s, same s s)
    (trans : ∀ {r s t}, same r s → same s t → same r t) (acts : List (Act σ))
    (back : ∀ f, f ∈ acts → ∀ s, same ((f s).2 (f s).1) s)
    (alike : ∀ f, f ∈ acts → ∀ s x y, same x y → same ((f s).2 x) ((f s).2 y))
    (s : σ) (journal : List (σ → σ)) :
    same (undo acts.length (act acts s journal).2 (act acts s journal).1) s := by
  suffices H : ∀ (acts : List (Act σ)) (s : σ) (journal : List (σ → σ)) (k : Nat),
      (∀ f, f ∈ acts → ∀ s, same ((f s).2 (f s).1) s) →
      (∀ f, f ∈ acts → ∀ s x y, same x y → same ((f s).2 x) ((f s).2 y)) →
      ∃ t, same t s ∧ undo (acts.length + k) (act acts s journal).2 (act acts s journal).1 =
        undo k journal t by
    obtain ⟨t, ht, e⟩ := H acts s journal 0 back alike
    have : undo 0 journal t = t := by cases journal <;> rfl
    rw [Nat.add_zero] at e
    rw [e, this]
    exact ht
  intro acts
  induction acts with
  | nil => exact fun s journal k _ _ => ⟨s, refl s, by simp [act]⟩
  | cons f fs ih =>
    intro s journal k back alike
    obtain ⟨t, ht, e⟩ := ih (f s).1 ((f s).2 :: journal) (k + 1)
      (fun g hg => back g (.tail _ hg)) (fun g hg => alike g (.tail _ hg))
    refine ⟨(f s).2 t, trans (alike f (.head _) s _ _ ht) (back f (.head _) s), ?_⟩
    have n : (f :: fs).length + k = fs.length + (k + 1) := by simp; omega
    rw [n]
    exact e

/-! ## What cannot be done better

The theorems above say that something is enough. These say that no less would do. -/

/-- What a full search and the looks before it cost if the look is needed `n` times
and the search follows after `k` looks. After that, there is nothing left to see. -/
def outlay (look price k n : Nat) : Nat := if n < k then n * look else k * look + price

/-- Searching once looks have cost as much as a search (`k` is the first such time)
costs at most twice what hindsight would, plus one look. Nobody has to know how often
the look will be needed. -/
theorem break_even {look price k : Nat} (first : (k - 1) * look < price ∨ k = 0)
    (due : price ≤ k * look) (n : Nat) :
    outlay look price k n ≤ 2 * min (n * look) price + look := by
  unfold outlay
  split
  · have : n * look ≤ (k - 1) * look := Nat.mul_le_mul_right _ (by omega)
    omega
  · have : k * look ≤ n * look := Nat.mul_le_mul_right _ (by omega)
    rcases first with first | rfl
    · have : k * look ≤ (k - 1) * look + look := by
        rw [← Nat.succ_mul]; exact Nat.mul_le_mul_right _ (by omega)
      omega
    · omega

/-- Whatever the rule, there is a case in which it pays twice what hindsight would, and
more than that unless it searches exactly when looks have cost as much as a search. So
the factor of two cannot be improved, and the price has to be the true one. -/
theorem break_even_is_optimal (look price k : Nat) :
    2 * min (k * look) price ≤ outlay look price k k ∧
      (k * look ≠ price → 2 * min (k * look) price < outlay look price k k) := by
  simp only [outlay, Nat.lt_irrefl, if_false]
  omega

/-- If everything in `A` has a hole in `B` and no two share one, `B` is as long. -/
theorem holes_suffice {β : Type} {R : α → β → Prop} : ∀ {A : List α} {B : List β},
    (∀ a, a ∈ A → ∃ b, b ∈ B ∧ R a b) →
    A.Pairwise (fun a a' => ∀ b, ¬(R a b ∧ R a' b)) → A.length ≤ B.length
  | [], _, _, _ => by simp
  | a :: A, B, has, alone => by
    classical
    obtain ⟨b, hb, r⟩ := has a (.head _)
    rw [List.pairwise_cons] at alone
    have := holes_suffice (A := A) (B := B.erase b) (fun a' ha' => by
      obtain ⟨b', hb', r'⟩ := has a' (.tail _ ha')
      have ne : b' ≠ b := fun e => alone.1 a' ha' b ⟨r, e ▸ r'⟩
      exact ⟨b', (List.mem_erase_of_ne ne).2 hb', r'⟩) alone.2
    rw [List.length_erase_of_mem hb] at this
    have := List.length_pos_of_mem hb
    simp only [List.length_cons]
    omega

/-- The links in a list. -/
def among (L : List (α × α)) : Links α := fun a b => (a, b) ∈ L

theorem among_cons {L : List (α × α)} :
    Conn (among ((u, v) :: L)) a b ↔ Conn (add (among L) u v) a b := by
  constructor <;> refine Conn.mono fun x y e => ?_
  · rcases List.mem_cons.1 e with e | e
    · exact .inr (by simpa using e)
    · exact .inl e
  · rcases e with e | ⟨rfl, rfl⟩
    · exact .tail _ e
    · exact .head _

/-- Each link joins at most two islands, so among the things `R` at least
`R.length - L.length` are left on islands of their own. -/
theorem links_leave_apart {R : List α} (once : R.Nodup) : ∀ L : List (α × α),
    ∃ A : List α, (∀ a, a ∈ A → a ∈ R) ∧ A.Pairwise (fun a b => ¬ Conn (among L) a b) ∧
      R.length ≤ L.length + A.length
  | [] => by
    refine ⟨R, fun _ h => h, once.imp fun ne h => ?_, by simp⟩
    cases h with
    | refl => exact ne rfl
    | step e _ => simp [among] at e
  | (u, v) :: L => by
    classical
    obtain ⟨A, sub, apart, long⟩ := links_leave_apart once L
    have lose : ∀ A : List α, A.Pairwise (fun a b => ¬ Conn (among L) a b) →
        A.length ≤ (A.filter fun x => ¬ Conn (among L) u x).length + 1 := by
      intro A
      induction A with
      | nil => simp
      | cons a A ih =>
        intro apart
        rw [List.pairwise_cons] at apart
        by_cases c : Conn (among L) u a
        · have : (A.filter fun x => ¬ Conn (among L) u x) = A :=
            List.filter_eq_self.2 fun x hx => by
              simpa using fun h => apart.1 x hx (c.symm.trans h)
          rw [List.filter_cons_of_neg (by simpa using c), this]
          simp
        · have := ih apart.2
          simp only [List.filter_cons, c, not_false_eq_true, decide_true, if_true,
            List.length_cons]
          omega
    refine ⟨A.filter fun x => ¬ Conn (among L) u x, fun a h => sub a (List.mem_filter.1 h).1,
      (apart.sublist List.filter_sublist).imp_of_mem fun ha hb no h => ?_, ?_⟩
    · have ha := of_decide_eq_true (List.mem_filter.1 ha).2
      have hb := of_decide_eq_true (List.mem_filter.1 hb).2
      rcases add_across.1 (among_cons.1 h) with h | h | h
      · exact no h
      · exact ha h.1.symm
      · exact hb h.2
    · have := lose A apart
      simp only [List.length_cons]
      omega

/-- Links of which each joined two islands when it was added. -/
inductive Forest : List (α × α) → Prop
  | nil : Forest []
  | cons {L u v} : ¬ Conn (among L) u v → Forest L → Forest ((u, v) :: L)

theorem forest_leaves_few {R : List α} {L : List (α × α)} (forest : Forest L)
    (inside : ∀ e, e ∈ L → e.1 ∈ R ∧ e.2 ∈ R) :
    ∃ S : List α, L.length + S.length = R.length ∧
      ∀ x, x ∈ R → ∃ s, s ∈ S ∧ Conn (among L) x s := by
  classical
  induction forest with
  | nil => exact ⟨R, by simp, fun x h => ⟨x, h, .refl x⟩⟩
  | @cons L u v new _ ih =>
    obtain ⟨S, size, all⟩ := ih fun e h => inside e (.tail _ h)
    obtain ⟨s, hs, us⟩ := all u (inside _ (.head _)).1
    obtain ⟨t, ht, vt⟩ := all v (inside _ (.head _)).2
    have ne : t ≠ s := fun e => new (us.trans (e ▸ vt).symm)
    refine ⟨S.erase s, ?_, fun x hx => ?_⟩
    · have := List.length_pos_of_mem hs
      rw [List.length_erase_of_mem hs, List.length_cons]
      omega
    · obtain ⟨r, hr, xr⟩ := all x hx
      by_cases e : r = s
      · subst e
        exact ⟨t, (List.mem_erase_of_ne ne).2 ht,
          among_cons.2 (add_across.2 (.inr (.inl ⟨xr.trans us.symm, vt⟩)))⟩
      · exact ⟨r, (List.mem_erase_of_ne e).2 hr, among_cons.2 (add_across.2 (.inl xr))⟩

/-- No set of links with the same islands is smaller than a spanning forest. So what a
shard sends to the coordinator is the shortest list of links that will do. -/
theorem forest_is_smallest {L L' : List (α × α)} (forest : Forest L)
    (same : ∀ a b, Conn (among L) a b ↔ Conn (among L') a b) : L.length ≤ L'.length := by
  classical
  -- The ends of the forest's links, each once.
  let ends := L.flatMap fun e => [e.1, e.2]
  obtain ⟨R, once, all⟩ : ∃ R : List α, R.Nodup ∧ ∀ x, x ∈ ends → x ∈ R := by
    generalize ends = xs
    induction xs with
    | nil => exact ⟨[], .nil, by simp⟩
    | cons x xs ih =>
      obtain ⟨R, once, all⟩ := ih
      by_cases h : x ∈ R
      · exact ⟨R, once, fun y hy => (List.mem_cons.1 hy).elim (· ▸ h) (all y)⟩
      · exact ⟨x :: R, List.nodup_cons.2 ⟨h, once⟩, fun y hy =>
          (List.mem_cons.1 hy).elim (· ▸ .head _) fun hy => .tail _ (all y hy)⟩
  obtain ⟨S, size, near⟩ := forest_leaves_few (R := R) forest fun e he =>
    ⟨all _ (List.mem_flatMap.2 ⟨e, he, by simp⟩), all _ (List.mem_flatMap.2 ⟨e, he, by simp⟩)⟩
  obtain ⟨A, sub, apart, long⟩ := links_leave_apart once L'
  have := holes_suffice (R := Conn (among L)) (fun a ha => near a (sub a ha))
    (apart.imp fun no b ⟨h, k⟩ => no ((same _ _).1 (h.trans k.symm)))
  omega

def Block.AtMost {ε : Type} (m k : Nat) : (h : Nat) → Block ε h → Prop
  | 0, entries => List.length entries ≤ m
  | h + 1, kids => List.length kids ≤ k ∧
      ∀ b ∈ (show List (Block ε h) from kids), Block.AtMost m k h b

/-- A tree of height `h` has room for `m * k ^ h` entries, however it is arranged. So
the height grows as the logarithm at the least, too: with blocks of these sizes, no
tree gets to the root in fewer steps than the logarithm of its length to base `k`. -/
theorem no_tree_is_lower {ε : Type} {m k : Nat} :
    ∀ {h : Nat} {b : Block ε h}, b.AtMost m k h → (b.flatten h).length ≤ m * k ^ h
  | 0, _, small => by simpa [Block.flatten, Block.AtMost] using small
  | h + 1, kids, ⟨few, small⟩ => by
    have each : ∀ ks : List (Block ε h), (∀ b ∈ ks, Block.AtMost m k h b) →
        (Block.flatten (h + 1) ks).length ≤ List.length ks * (m * k ^ h) := by
      intro ks
      induction ks with
      | nil => simp [Block.flatten]
      | cons b ks ih =>
        intro small
        have h1 := no_tree_is_lower (small b (.head _))
        have h2 := ih fun b m => small b (.tail _ m)
        simp only [Block.flatten, List.flatMap_cons, List.length_append, List.length_cons,
          Nat.succ_mul] at *
        omega
    calc (Block.flatten (h + 1) kids).length
        ≤ List.length kids * (m * k ^ h) := each kids small
      _ ≤ k * (m * k ^ h) := Nat.mul_le_mul_right _ few
      _ = m * k ^ (h + 1) := by rw [Nat.pow_succ]; ac_rfl

/-- Whatever the encoding, `b` bits tell at most `2 ^ b` states apart. -/
theorem bits_needed {σ : Type} {states : List σ} (once : states.Nodup) {b : Nat}
    (encode : σ → Nat) (short : ∀ s, encode s < 2 ^ b)
    (exact : ∀ s t, encode s = encode t → s = t) : states.length ≤ 2 ^ b := by
  have := holes_suffice (R := fun s n => encode s = n) (A := states) (B := List.range (2 ^ b))
    (fun s _ => ⟨_, List.mem_range.2 (short s), rfl⟩)
    (once.imp fun ne _ ⟨h, k⟩ => ne (exact _ _ (h.trans k.symm)))
  simpa using this

/-- A deadline `s` or `t` shares a word with other fields, which are the same in both
words and take the lower `2 ^ k`. The larger word is then the one with the later
deadline, so one atomic maximum renews a link and leaves the rest alone. -/
theorem packed_order {k rest : Nat} (s t : Nat) (small : rest < 2 ^ k) :
    max (s * 2 ^ k + rest) (t * 2 ^ k + rest) = max s t * 2 ^ k + rest ∧
      (max s t * 2 ^ k + rest) / 2 ^ k = max s t ∧
      (max s t * 2 ^ k + rest) % 2 ^ k = rest := by
  refine ⟨?_, ?_, ?_⟩
  · rcases Nat.le_total s t with h | h
    · have := Nat.mul_le_mul_right (2 ^ k) h
      rw [Nat.max_eq_right h]; omega
    · have := Nat.mul_le_mul_right (2 ^ k) h
      rw [Nat.max_eq_left h]; omega
  · rw [Nat.add_comm, Nat.add_mul_div_right _ _ (Nat.two_pow_pos k), Nat.div_eq_of_lt small,
      Nat.zero_add]
  · rw [Nat.add_comm, Nat.add_mul_mod_self_right, Nat.mod_eq_of_lt small]

/-! ## What leaves a part

Every spare has a word of 64 bits. Each block of a tree keeps the exclusive or of the
words at its vertices, where a spare counts at both ends. -/

abbrev Word := BitVec 64

/-- A spare: its ends and its word. -/
abbrev Worded (α : Type) := α × α × Word

section Leaving
variable {α : Type} [DecidableEq α]

/-- The words combined over a list. -/
def combine {β : Type} (f : β → Word) : List β → Word
  | [] => 0
  | b :: bs => f b ^^^ combine f bs

/-- What a vertex keeps: the words of the spares at it. -/
def wordAt (L : List (Worded α)) (x : α) : Word :=
  combine (fun e => (if e.1 = x then e.2.2 else 0) ^^^ (if e.2.1 = x then e.2.2 else 0)) L

/-- Whether exactly one end of `e` is in the part `R`. -/
def leaves (R : List α) (e : Worded α) : Bool := decide (e.1 ∈ R) != decide (e.2.1 ∈ R)

theorem combine_xor {β : Type} (f g : β → Word) : ∀ l : List β,
    combine (fun b => f b ^^^ g b) l = combine f l ^^^ combine g l
  | [] => by simp [combine]
  | b :: bs => by simp only [combine, combine_xor f g bs]; ac_rfl

theorem combine_append {β : Type} (f : β → Word) : ∀ l m : List β,
    combine f (l ++ m) = combine f l ^^^ combine f m
  | [], m => by simp [combine]
  | b :: l, m => by simp only [List.cons_append, combine, combine_append f l m]; ac_rfl

theorem combine_one (u : α) (w : Word) : ∀ {R : List α}, R.Nodup →
    combine (fun x => if u = x then w else 0) R = if u ∈ R then w else 0
  | [], _ => by simp [combine]
  | x :: R, once => by
    rw [List.nodup_cons] at once
    simp only [combine, combine_one u w once.2, List.mem_cons]
    by_cases h : u = x
    · subst h; simp [once.1]
    · simp [h]

/-- The words of a part add up to the words of the spares that leave it. All others
cancel out, wherever they are and whatever their words. -/
theorem inner_links_cancel {R : List α} (once : R.Nodup) : ∀ L : List (Worded α),
    combine (wordAt L) R = combine (·.2.2) (L.filter (leaves R))
  | [] => by
    have : ∀ R : List α, combine (wordAt []) R = 0 := by
      intro R
      induction R with
      | nil => rfl
      | cons x R ih => simp [combine, ih, wordAt]
    simp [this, combine]
  | (u, v, w) :: L => by
    have step : wordAt ((u, v, w) :: L) = fun x =>
        ((if u = x then w else 0) ^^^ (if v = x then w else 0)) ^^^ wordAt L x := rfl
    rw [step, combine_xor, combine_xor, combine_one u w once, combine_one v w once,
      inner_links_cancel once L]
    by_cases hu : u ∈ R <;> by_cases hv : v ∈ R <;>
      simp [hu, hv, leaves, combine]

/-- So if nothing leaves, the word is zero. Any other word proves that something does,
which means that the island has not split. -/
theorem nothing_leaves {R : List α} (once : R.Nodup) {L : List (Worded α)}
    (closed : ∀ e, e ∈ L → leaves R e = false) : combine (wordAt L) R = 0 := by
  rw [inner_links_cancel once, List.filter_eq_nil_iff.2 (by simpa using closed)]
  rfl

/-- And if one leaves, the word is its own, which tells which one it is. -/
theorem only_one_leaves {R : List α} (once : R.Nodup) {L : List (Worded α)} {e : Worded α}
    (only : L.filter (leaves R) = [e]) : combine (wordAt L) R = e.2.2 := by
  rw [inner_links_cancel once, only]
  simp [combine]

/-- If something leaves, then whatever the words of the others are, exactly one of the
2 ^ 64 words that `e` might have makes the total a given `t`, such as zero. So a wrong
"nothing leaves" has a chance of 1 in 2 ^ 64 if the words are random, for any links. -/
theorem chance_is_one_word (others : List Word) (t : Word) :
    ∃ w, w ^^^ combine id others = t ∧ ∀ w', w' ^^^ combine id others = t → w' = w := by
  refine ⟨t ^^^ combine id others, ?_, fun w' h => ?_⟩
  · rw [BitVec.xor_assoc, BitVec.xor_self, BitVec.xor_zero]
  · rw [← h, BitVec.xor_assoc, BitVec.xor_self, BitVec.xor_zero]

/-- A spare that comes or goes changes nothing in a block that holds both of its ends.
So an update can stop at the first block that does. -/
theorem update_stops {R : List α} (once : R.Nodup) {u v : α} (w : Word) (hu : u ∈ R)
    (hv : v ∈ R) (L : List (Worded α)) :
    combine (wordAt ((u, v, w) :: L)) R = combine (wordAt L) R := by
  rw [inner_links_cancel once, inner_links_cancel once]
  simp [leaves, hu, hv]

end Leaving

/-- The words are a keyed permutation: each step can be undone, so no two edges have the
same word, and a word tells its edge. -/
theorem shift_undone (x : Word) :
    (x ^^^ x >>> 30) ^^^ (x ^^^ x >>> 30) >>> 30 ^^^ (x ^^^ x >>> 30) >>> 60 = x ∧
    (x ^^^ x >>> 27) ^^^ (x ^^^ x >>> 27) >>> 27 ^^^ (x ^^^ x >>> 27) >>> 54 = x ∧
    (x ^^^ x >>> 31) ^^^ (x ^^^ x >>> 31) >>> 31 ^^^ (x ^^^ x >>> 31) >>> 62 = x := by
  refine ⟨?_, ?_, ?_⟩ <;>
  · apply BitVec.eq_of_getLsbD_eq
    intro i hi
    simp only [BitVec.getLsbD_xor, BitVec.getLsbD_ushiftRight]
    have far : ∀ j, 64 ≤ j → x.getLsbD j = false := fun j h => BitVec.getLsbD_of_ge x j h
    simp only [← Nat.add_assoc]
    grind

theorem factors_undone (x : Word) :
    x * 0xBF58476D1CE4E5B9 * 0x96DE1B173F119089 = x ∧
    x * 0x94D049BB133111EB * 0x319642B2D24D8EC3 = x := by
  constructor <;> rw [BitVec.mul_assoc]
  · exact (congrArg (x * ·) (by decide)).trans (BitVec.mul_one x)
  · exact (congrArg (x * ·) (by decide)).trans (BitVec.mul_one x)

end Archipelago

#print axioms Archipelago.add_across
#print axioms Archipelago.split_in_two
#print axioms Archipelago.sweep_is_exact
#print axioms Archipelago.few_levels
#print axioms Archipelago.link_is_tour
#print axioms Archipelago.cut_is_tour
#print axioms Archipelago.total_is_of_walk
#print axioms Archipelago.trees_are_shallow
#print axioms Archipelago.continue_is_safe
#print axioms Archipelago.confirmed_survives
#print axioms Archipelago.last_piece_is_closed
#print axioms Archipelago.closed_pieces_are_islands
#print axioms Archipelago.shed_are_tours
#print axioms Archipelago.slices_agree
#print axioms Archipelago.swap_is_invisible
#print axioms Archipelago.handle_is_current
#print axioms Archipelago.break_even
#print axioms Archipelago.break_even_is_optimal
#print axioms Archipelago.forest_is_smallest
#print axioms Archipelago.no_tree_is_lower
#print axioms Archipelago.bits_needed
#print axioms Archipelago.packed_order
#print axioms Archipelago.nothing_leaves
#print axioms Archipelago.only_one_leaves
#print axioms Archipelago.chance_is_one_word
#print axioms Archipelago.update_stops
#print axioms Archipelago.shift_undone
#print axioms Archipelago.factors_undone
