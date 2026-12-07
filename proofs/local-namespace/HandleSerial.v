(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Lia.
Require Import PinSweep.
Import ListNotations.

(* The limit is a count of CURRENTLY pinned serials. The upper bound applies
   to the highest serial EVER issued in this session. They are not interchangeable. *)
Inductive admission := NoSlot | CheckedSuccessor.
Definition choose_serial (full : bool) := if full then NoSlot else CheckedSuccessor.
Definition select limit bound count last := match choose_serial (limit <=? count) with
  | NoSlot => None | CheckedSuccessor => if last <? bound then Some (S last) else None end.
Theorem serial_exact limit bound count last h : select limit bound count last = Some h <->
  count < limit /\ last < bound /\ h = S last.
Proof.
  unfold select,choose_serial. destruct (limit <=? count) eqn:E, (last <? bound) eqn:F;
    try apply Nat.leb_le in E; try apply Nat.leb_gt in E;
    try apply Nat.ltb_ge in F; try apply Nat.ltb_lt in F; split; intuition congruence || lia.
Qed.
Theorem serial_refused limit bound count last : select limit bound count last = None <->
  limit <= count \/ bound <= last.
Proof.
  unfold select,choose_serial. destruct (limit <=? count) eqn:E, (last <? bound) eqn:F;
    try apply Nat.leb_le in E; try apply Nat.leb_gt in E;
    try apply Nat.ltb_ge in F; try apply Nat.ltb_lt in F; split; intuition congruence || lia.
Qed.

Section Session.
Context {Inode : Type}.
Variables limit bound : nat.
Definition binding := (Inode * nat)%type.
(* issued is ghost history. Only last and the active serials need storage.
   An unsuccessful open/create issues no handle and stutters. Issue covers a
   successful exclusive plan/install pair; no interleaved allocator call. *)
Inductive session : nat -> list binding -> list binding -> Prop :=
| Start : session 0 [] []
| Issue last active issued i h : session last active issued ->
    select limit bound (length active) last = Some h ->
    session h ((i,h)::active) ((i,h)::issued)
| Retire last active issued keep : session last active issued ->
    session last (filter keep active) issued.

Lemma filter_short (keep : binding -> bool) xs : length (filter keep xs) <= length xs.
Proof. induction xs as [|x xs IH]; cbn; [lia|destruct (keep x); cbn; lia]. Qed.
Theorem serial_bounds last active issued : session last active issued ->
  last <= bound /\ length active <= limit /\ incl active issued /\
  forall i h, In (i,h) issued -> 0 < h <= last.
Proof.
  intros H; induction H as [|last active issued i h Hist IH E|last active issued keep Hist IH].
  - split; [lia|]. split; [cbn; lia|]. split; [apply incl_refl|intros i h F; inversion F].
  - apply serial_exact in E as [Room [Bound ->]]. destruct IH as [B [L [Sub R]]].
    cbn. split; [lia|]. split; [lia|]. split.
    + intros q [Eq|Old]; cbn; auto.
    + intros j n [Eq|Old]; [inversion Eq; lia|specialize (R _ _ Old); lia].
  - destruct IH as [B [L [Sub R]]]. split; [exact B|]. split; [pose proof (filter_short keep active); lia|].
    split; [intros q Q; apply filter_In in Q; apply Sub; tauto|exact R].
Qed.
Theorem strictly_fresh last active issued h : session last active issued ->
  select limit bound (length active) last = Some h -> forall i old, In (i,old) issued -> old < h.
Proof. intros H E i old Old. apply serial_exact in E. destruct (serial_bounds _ _ _ H) as [_ [_ [_ R]]].
  specialize (R _ _ Old); lia. Qed.
Theorem issued_owned last active issued : session last active issued -> owned issued.
Proof.
  intro H; induction H as [|last active issued i h Hist IH E|last active issued keep Hist IH];
    [intros j k x F; inversion F| |exact IH].
  intros j k x [A|A] [B|B].
  - congruence.
  - inversion A; subst. pose proof (strictly_fresh _ _ _ _ Hist E _ _ B); lia.
  - inversion B; subst. pose proof (strictly_fresh _ _ _ _ Hist E _ _ A); lia.
  - exact (IH _ _ _ A B).
Qed.
(* Discharge the pin-sweep ownership premise even for a traversal containing
   only the attachment's subset of the session's active bindings. *)
Corollary sweep_rows_owned last active issued rows : session last active issued ->
  incl rows active -> owned rows.
Proof. intros H Sub i j h A B. destruct (serial_bounds _ _ _ H) as [_ [_ [Log _]]].
  apply (issued_owned _ _ _ H i j h); auto. Qed.
End Session.
