(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat Strings.Byte NArith.NArith Bool.Bool Lia.
Require RootCatalog TakeoverReceipt SelectedRepair Frame.
Import ListNotations.
Local Open Scope N_scope.
(* Frame.disk maps byte offsets to one block of octets or a read failure. *)
Definition relative_with {A} (plus times rem:A->A->A) one two block generation :=
 times (plus one (rem generation two)) block.
Definition places_with {A} (plus:A->A->A) hi rel := (rel,plus hi rel).
Definition offsets size g := places_with N.add (size-Frame.label) (relative_with N.add N.mul N.modulo 1 2 Frame.block g).
Theorem offsets_in_labels size g : Frame.layout size -> let '(p,b):=offsets size g in
 Frame.block<=p /\ p+Frame.block<=Frame.label /\ size-Frame.label+Frame.block<=b /\ b+Frame.block<=size.
Proof. intros (L&_);unfold offsets,places_with,relative_with,Frame.label,Frame.block in *;cbn iota zeta.
 generalize (N.mod_lt g 2 ltac:(discriminate));generalize (g mod 2);intros k K;repeat split;lia. Qed.
Fixpoint octets (ns:list N) : option (list byte) := match ns with []=>Some []|n::xs=>
 match Byte.of_N n,octets xs with Some b,Some bs=>Some (b::bs)|_,_=>None end end.
Lemma octets_exact ns bs : octets ns=Some bs <-> ns=RootCatalog.nums bs.
Proof. revert bs;induction ns as [|n ns IH];intros bs;split.
 - intros [= <-];reflexivity.
 - destruct bs;cbn;congruence.
 - cbn [octets];destruct (Byte.of_N n) as [b|] eqn:B, (octets ns) as [xs|] eqn:S;try discriminate.
   intros [= <-];apply Byte.to_of_N in B;pose proof (proj1 (IH xs) eq_refl) as EQ;cbn [RootCatalog.nums map];congruence.
 - destruct bs as [|b bs];cbn [RootCatalog.nums map];try discriminate;intros [= -> E];cbn [octets];rewrite Byte.of_to_N,(proj2 (IH bs) E);reflexivity. Qed.
Definition slot seal ctx size parity (d:Frame.disk) addr := match d addr with Some ns=>
 if Nat.eqb (length ns) (N.to_nat Frame.block) then match octets ns with Some bs=>
 RootCatalog.inspect (RootSector.classify seal ctx (size-Frame.label) parity bs)|None=>None end else None|None=>None end.
Lemma slot_exact seal ctx size parity d addr s : slot seal ctx size parity d addr=Some s <->
 exists bs,d addr=Some(RootCatalog.nums bs) /\ RootCatalog.observed seal ctx size parity bs s.
Proof. unfold slot,RootCatalog.observed;split.
 - destruct (d addr) as [ns|] eqn:D;try discriminate;destruct (Nat.eqb _ _) eqn:L;try discriminate;destruct (octets ns) as [bs|] eqn:B;try discriminate.
   intro O;apply octets_exact in B;subst ns;apply Nat.eqb_eq in L;unfold RootCatalog.nums in L;rewrite length_map in L;exists bs;auto.
 - intros (bs&->&L&O);rewrite (proj2 (octets_exact _ bs) eq_refl);unfold RootCatalog.nums;rewrite length_map,L;exact O. Qed.
Definition pair seal ctx size (d:Frame.disk) parity := let '(p,b):=offsets size parity in
 match slot seal ctx size parity d p,slot seal ctx size parity d b with Some s,Some t=>Some(s,t)|_,_=>None end.
Definition both_at (d:Frame.disk) size parity bytes := let '(p,b):=offsets size parity in
 d p=Some (RootCatalog.nums bytes) /\ d b=Some (RootCatalog.nums bytes).
Local Opaque slot offsets.

Lemma same_bytes seal ctx size d parity p b r : RootHeader.sized ctx -> pair seal ctx size d parity=Some(p,b) ->
 TakeoverReceipt.mirror p b=Some r -> both_at d size parity (SelectedRepair.image seal ctx r).
Proof. intros C;unfold pair,both_at;destruct (offsets size parity) as [pa ba].
 destruct (slot seal ctx size parity d pa) eqn:P,(slot seal ctx size parity d ba) eqn:B;try discriminate;intros [= <- <-] M.
 apply slot_exact in P as (ps&P&O);apply slot_exact in B as (bs&B&U).
 destruct (TakeoverReceipt.mirror_bytes _ _ _ _ _ _ _ _ _ C O U M) as (->&->&_);auto. Qed.
Record slots := Four {p:RootCatalog.slot;b:RootCatalog.slot;x:RootCatalog.slot;y:RootCatalog.slot}.
Definition read seal ctx size d (prior_even:bool) := match pair seal ctx size d 0,pair seal ctx size d 1 with
 |Some(ep,eb),Some(op,ob)=>Some(if prior_even then Four ep eb op ob else Four op ob ep eb)|_,_=>None end.
Definition witnesses seal ctx size d (prior_even:bool) old tip :=
 both_at d size (if prior_even then 0 else 1) (SelectedRepair.image seal ctx old) /\
 both_at d size (if prior_even then 1 else 0) (SelectedRepair.image seal ctx tip).
Local Opaque pair.

Theorem read_mirrors seal ctx size d even q old tip : RootHeader.sized ctx -> read seal ctx size d even=Some q ->
 TakeoverReceipt.mirror (p q) (b q)=Some old -> TakeoverReceipt.mirror (x q) (y q)=Some tip -> witnesses seal ctx size d even old tip.
Proof. intros C;unfold read,witnesses;destruct (pair seal ctx size d 0) as [[ep eb]|] eqn:E, (pair seal ctx size d 1) as [[op ob]|] eqn:O;try discriminate.
 destruct even;intros [= <-] M N;split.
 - exact (same_bytes seal ctx size d 0 ep eb old C E M).
 - exact (same_bytes seal ctx size d 1 op ob tip C O N).
 - exact (same_bytes seal ctx size d 1 op ob old C O M).
 - exact (same_bytes seal ctx size d 0 ep eb tip C E N). Qed.
