(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Stable generation projection of the two alternating root descriptor pairs.
   See assurance.md for what is assumed about bytes, barriers and custody. *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

Inductive sector := Blank | Damaged | Valid (generation : nat).
Inductive copy := Primary | Backup.
Definition pair := copy -> sector.
Definition disk := bool -> pair. (* parity of generation -> label area -> sector *)
Definition empty : disk := fun _ _ => Blank.
Definition replace (d : disk) (p : bool) (q : pair) : disk :=
  fun k => if Bool.eqb k p then q else d k.
Definition generation s := match s with Valid g => g | _ => 0 end.
Definition highest_pair (q : pair) := Nat.max (generation (q Primary)) (generation (q Backup)).
Definition highest (d : disk) := Nat.max (highest_pair (d false)) (highest_pair (d true)).
Definition mirrored (d : disk) g := forall c, d (Nat.odd g) c = Valid g.

(* Stable outcomes at the crash cut, not four return codes. In particular a
   failed flush or lost reply does not tell us that a write failed to persist. *)
Inductive outcome := Unchanged | Zeroed | Torn | Whole.
Definition persist o old g :=
  match o with Unchanged => old | Zeroed => Blank | Torn => Damaged | Whole => Valid g end.
Inductive cut := AtBackup (o : outcome) | AtPrimary (o : outcome) | Acknowledged.
Definition publish (d : disk) g t : disk :=
  let p := Nat.odd g in
  replace d p (fun c => match t, c with
    | AtBackup _, Primary => d p Primary
    | AtBackup o, Backup => persist o (d p Backup) g
    | AtPrimary o, Primary => persist o (d p Primary) g
    | _, _ => Valid g
    end).
Definition after_reply (floor g : nat) t := match t with Acknowledged => g | _ => floor end.

Definition other c := match c with Primary => Backup | Backup => Primary end.
Definition repair (d : disk) g dest o :=
  let p := Nat.odd g in
  replace d p (fun c => match dest, c with
    | Primary, Primary | Backup, Backup => persist o (d p c) g
    | _, _ => d p c
    end).

(* floor is ghost state: the greatest generation whose publication returned
   success. It is not stored on disk and is never a parameter to selection. *)
Inductive reachable : disk -> nat -> Prop :=
| Fresh : reachable empty 0
| Rotate d floor t : reachable d floor ->
    (highest d = 0 \/ mirrored d (highest d)) ->
    reachable (publish d (S (highest d)) t) (after_reply floor (S (highest d)) t)
(* Repair may target the selected tip or its predecessor before rotation. *)
| Stabilize d floor g dest o : reachable d floor ->
    d (Nat.odd g) (other dest) = Valid g -> d (Nat.odd g) dest <> Valid g ->
    reachable (repair d g dest o) floor.

Lemma copy_le_highest d p c : generation (d p c) <= highest d.
Proof. destruct p, c; unfold highest, highest_pair; lia. Qed.
Lemma mirror_le_highest d g : mirrored d g -> g <= highest d.
Proof.
  intro H. pose proof (copy_le_highest d (Nat.odd g) Primary) as B.
  rewrite H in B. exact B.
Qed.
Lemma rotate_keeps_tip d g t :
  mirrored d g -> mirrored (publish d (S g) t) g.
Proof.
  intros H c. unfold publish, replace. rewrite Nat.odd_succ, <- Nat.negb_odd.
  specialize (H c). destruct (Nat.odd g); exact H.
Qed.
Lemma acknowledged_mirrors d g : mirrored (publish d g Acknowledged) g.
Proof. intro c. unfold publish, replace. destruct (Nat.odd g), c; reflexivity. Qed.
Lemma repair_keeps_mirror d g dest o w :
  d (Nat.odd g) (other dest) = Valid g -> d (Nat.odd g) dest <> Valid g ->
  mirrored d w -> mirrored (repair d g dest o) w.
Proof.
  intros Src Different M c. unfold repair, replace.
  destruct (Bool.eqb_spec (Nat.odd w) (Nat.odd g)) as [E | NE]; [|apply M].
  (* A different witness pair cannot be the repair target: its two sectors
     agree, whereas source and destination at the repair parity differ. *)
  exfalso. apply Different. rewrite <- E in Src |- *. rewrite M in Src |- *.
  exact Src.
Qed.

(* Acknowledgment leaves two witnesses. An interrupted rotation or even an
   interrupted stabilization cannot destroy the last such pair at the floor
   or higher. This is stronger than just remembering a maximum in RAM. *)
Theorem durable_pair d floor : reachable d floor ->
  floor = 0 \/ exists g, floor <= g /\ mirrored d g.
Proof.
  intro H. induction H as [|d f t R IH Ready|d f g dest o R IH Src Different].
  - now left.
  - assert (Bound : f <= highest d).
    { destruct IH as [-> | [w [L M]]]; [lia |].
      pose proof (mirror_le_highest d w M); lia. }
    assert (Kept : f = 0 \/ exists g, f <= g /\ mirrored (publish d (S (highest d)) t) g).
    { destruct Ready as [Z | M]; [left; lia |]. right. exists (highest d).
      split; [exact Bound | now apply rotate_keeps_tip]. }
    destruct t; try exact Kept. right. exists (S (highest d)).
    split; [apply Nat.le_refl | apply acknowledged_mirrors].
  - destruct IH as [Z | [w [L M]]]; [now left |]. right. exists w.
    split; [exact L | now apply repair_keeps_mirror].
Qed.

(* Projection of the generation checks in retained_roots. Zero here means
   the pair is blank, not an importable genesis descriptor. Identity, parity,
   checksum, ancestry, graph checks and a caller floor can additionally refuse. *)
Definition candidate (q : pair) : option nat :=
  match q Primary, q Backup with
  | Blank, Blank => Some 0
  | Valid a, Valid b => if (a =? b) || (a + 2 =? b) then Some (Nat.max a b) else None
  | Valid a, _ | _, Valid a => Some a
  | _, _ => None
  end.
(* The held tip is g+1. The first publication write to g+2 replaces the
   predecessor's backup at the same parity as g. If it tears, the old
   backup cannot witness g, even if it was perfectly valid at admission. *)
Theorem torn_backup_requires_prior_primary d g :
  candidate (publish d (S (S g)) (AtBackup Torn) (Nat.odd (S (S g)))) = Some g
  <-> d (Nat.odd g) Primary = Valid g.
Proof.
  change (candidate (publish d (S (S g)) (AtBackup Torn) (Nat.odd g)) = Some g <-> d (Nat.odd g) Primary = Valid g).
  unfold publish, replace, candidate. change (Nat.odd (S (S g))) with (Nat.odd g).
  destruct (Nat.odd g); cbn [Bool.eqb persist];
    [destruct (d true Primary) | destruct (d false Primary)]; split; congruence.
Qed.
(* The first pool root has no predecessor. Otherwise only the predecessor's
   primary is evidence for rotation: its backup is about to be overwritten. *)
Definition rotate_with {X R} (cases:R -> (X->R) -> R) (first:R) (primary:X->R) := cases first primary.
Definition may_rotate (d:disk) (prior:option nat) :=
  rotate_with (fun yes check => match prior with None=>yes | Some g=>check g end) true
    (fun g => match d (Nat.odd g) Primary with Valid n=>Nat.eqb n g | _=>false end).
Theorem first_rotation d : may_rotate d None = true. Proof. reflexivity. Qed.
Theorem rotation_exact d g : may_rotate d (Some g)=true <->
  candidate (publish d (S (S g)) (AtBackup Torn) (Nat.odd (S (S g))))=Some g.
Proof. rewrite torn_backup_requires_prior_primary. unfold may_rotate,rotate_with.
  destruct (d (Nat.odd g) Primary); try (split;discriminate).
  rewrite Nat.eqb_eq;split;congruence. Qed.
Definition select (d : disk) : option nat :=
  match candidate (d false), candidate (d true) with
  | Some a, Some b => match Nat.max a b with 0 => None | S n => Some (S n) end
  | _, _ => None
  end.
Lemma candidate_max q n : candidate q = Some n -> highest_pair q = n.
Proof.
  unfold candidate, highest_pair. destruct (q Primary), (q Backup); simpl;
    try (intros [= <-]; now rewrite ?Nat.max_0_r); try discriminate.
  destruct ((_ =? _) || (_ =? _)); congruence.
Qed.
Lemma select_highest d n : select d = Some n -> highest d = n.
Proof.
  unfold select, highest. destruct (candidate (d false)) as [a|] eqn:A; try discriminate.
  destruct (candidate (d true)) as [b|] eqn:B; try discriminate.
  rewrite (candidate_max _ _ A), (candidate_max _ _ B).
  destruct (Nat.max a b); congruence.
Qed.
Theorem no_acknowledged_rollback d floor recovered :
  reachable d floor -> select d = Some recovered -> floor <= recovered.
Proof.
  intros R S. rewrite <- (select_highest _ _ S).
  destruct (durable_pair _ _ R) as [-> | [w [L M]]]; [lia |].
  pose proof (mirror_le_highest d w M); lia.
Qed.

(* Even a terminal loss confined to one label area cannot make an older
   generation pass selection. Refusal is allowed; this is not degraded import. *)
Corollary no_rollback_with_one_surviving_area d damaged floor recovered surviving :
  reachable d floor -> (forall p, damaged p surviving = d p surviving) ->
  select damaged = Some recovered -> floor <= recovered.
Proof.
  intros R Same S. rewrite <- (select_highest _ _ S).
  destruct (durable_pair _ _ R) as [-> | [w [L M]]]; [lia |].
  pose proof (copy_le_highest damaged (Nat.odd w) surviving) as B.
  rewrite Same, M in B. simpl in B. lia.
Qed.

(* Unlike the floor theorem, this also preserves availability of the
   generation selector across repair, whether the repaired pair is the tip or
   its predecessor. The other area must already hold the selected generation. *)
Theorem interrupted_repair_preserves_selection d g dest o :
  candidate (d (Nat.odd g)) = Some g ->
  d (Nat.odd g) (other dest) = Valid g ->
  select (repair d g dest o) = select d.
Proof.
  intros Was Source.
  assert (Same : forall p, candidate (repair d g dest o p) = candidate (d p)).
  { intro p. unfold repair, replace.
    destruct (Bool.eqb_spec p (Nat.odd g)) as [-> | Other]; [|reflexivity].
    rewrite Was. destruct dest, o; unfold candidate; cbn [other] in Source;
      cbn [persist]; try exact Was; rewrite Source; rewrite ?Nat.eqb_refl, ?Nat.max_id;
      reflexivity. }
  unfold select. now rewrite !Same.
Qed.

(* Takeover of tip g+1, with predecessor g available only from its backup.
   A cut in the primary repair leaves selection unchanged; if the repair
   completes, even tearing the very next backup write leaves g selectable
   at its parity. Neither conclusion assumes the repair advanced the tip. *)
Theorem predecessor_repair_then_rotate d g :
  candidate (d (Nat.odd g)) = Some g -> d (Nat.odd g) Backup = Valid g ->
  (forall o, select (repair d g Primary o) = select d) /\
  candidate (publish (repair d g Primary Whole) (S (S g)) (AtBackup Torn)
                     (Nat.odd (S (S g)))) = Some g.
Proof.
  intros Was Source. split.
  - intro o. exact (interrupted_repair_preserves_selection d g Primary o Was Source).
  - apply torn_backup_requires_prior_primary. unfold repair, replace.
    destruct (Nat.odd g); reflexivity.
Qed.

(* Without the barrier between descriptor writes, crash persistence can
   choose their outcomes independently. These two cuts are disallowed by
   the serialized backup-first protocol, not by checksums alone. *)
Definition unbarriered (d : disk) g primary backup :=
  let p := Nat.odd g in
  replace d p (fun c => persist (match c with
    | Primary => primary | Backup => backup end) (d p c) g).

Theorem unbarriered_double_tear_loses_witness d g :
  candidate (unbarriered d g Torn Torn (Nat.odd g)) = None.
Proof. unfold unbarriered, replace. now rewrite Bool.eqb_reflx. Qed.

Theorem unbarriered_primary_ahead_refused d g :
  d (Nat.odd (S (S g))) Backup = Valid g ->
  candidate (unbarriered d (S (S g)) Whole Unchanged (Nat.odd (S (S g)))) = None.
Proof.
  intros Old. unfold unbarriered, replace. rewrite Bool.eqb_reflx.
  change (candidate (fun c => match c with Primary => Valid (S (S g)) | Backup => d (Nat.odd (S (S g))) Backup end) = None).
  rewrite Old. cbn [candidate].
  assert (Reverse : Nat.eqb (S (S g)) g = false) by (apply Nat.eqb_neq; lia).
  assert (Far : Nat.eqb (S (S g) + 2) g = false) by (apply Nat.eqb_neq; lia).
  now rewrite Reverse, Far.
Qed.
