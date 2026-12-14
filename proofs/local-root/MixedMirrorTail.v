(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One serial volume writer records entry to pwrite, its return, and the
   return from fsync on the same monotonic clock used by the file writer.
   No storage event or causal explanation is inferred from these samples. *)
Record sample := Sample { write_start : nat; sync_start : nat; reply : nat }.
Definition after c a b := b - Nat.max c a.
Definition write_tail c s := after c (write_start s) (sync_start s).
Definition sync_tail c s := after c (sync_start s) (reply s).
Definition remaining c (samples : list sample) :=
  length (filter (fun s => c <? reply s) samples).

Theorem one_sample_partitions c s :
  write_start s <= sync_start s -> sync_start s <= reply s ->
  write_tail c s + sync_tail c s = after c (write_start s) (reply s).
Proof. unfold write_tail, sync_tail, after. lia. Qed.

Fixpoint total c samples :=
  match samples with
  | [] => 0
  | s :: rest => write_tail c s + sync_tail c s + total c rest
  end.

(* Samples are ordered and disjoint (one outstanding syscall sequence). *)
Inductive serial : nat -> nat -> list sample -> Prop :=
| serial_end lo hi : lo <= hi -> serial lo hi []
| serial_next lo hi s rest :
    lo <= write_start s -> write_start s <= sync_start s -> sync_start s <= reply s ->
    serial (reply s) hi rest -> serial lo hi (s :: rest).

Lemma serial_bounds lo hi xs : serial lo hi xs -> lo <= hi.
Proof. intro ordered. induction ordered; lia. Qed.

Lemma after_partition c a b d : a <= b -> b <= d ->
  after c a b + after c b d = after c a d.
Proof. unfold after. lia. Qed.

Theorem serial_tail_fits_wall_time lo hi xs :
  serial lo hi xs -> forall c, total c xs <= after c lo hi.
Proof.
  intro ordered. induction ordered; intro c; simpl; [lia|].
  rewrite one_sample_partitions by assumption.
  specialize (IHordered c).
  assert (finish : reply s <= hi) by (eapply serial_bounds; eassumption).
  assert (began : write_start s <= reply s) by lia.
  pose proof (after_partition c (write_start s) (reply s) hi began finish).
  assert (cut : Nat.max c lo <= Nat.max c (write_start s)) by lia.
  unfold after in *. lia.
Qed.

Theorem replies_exactly_on_boundary_are_not_remaining c samples :
  remaining c (Sample 0 0 c :: samples) = remaining c samples.
Proof. unfold remaining. simpl. now rewrite Nat.ltb_irrefl. Qed.

Example crossing_write_and_sync_use_only_time_after_boundary :
  write_tail 3 (Sample 2 4 8) = 1 /\ sync_tail 3 (Sample 2 4 8) = 4 /\
  write_tail 5 (Sample 2 4 8) = 0 /\ sync_tail 5 (Sample 2 4 8) = 3.
Proof. repeat split; reflexivity. Qed.

Print Assumptions one_sample_partitions.
Print Assumptions serial_tail_fits_wall_time.
Print Assumptions replies_exactly_on_boundary_are_not_remaining.
Print Assumptions crossing_write_and_sync_use_only_time_after_boundary.

Module SerialPair.
(* Design screen, not an assumption about the measured guest. Both writers
   resubmit immediately, and the volume finishes last (ties allowed).
   Allow at most one file-only decision to pass each waiting volume write. *)
Inductive turn := Volume | FileVolume | Pair | FilePair.
Fixpoint solos xs :=
  match xs with
  | [] => 0
  | (FileVolume | FilePair) :: rest => S (solos rest)
  | _ :: rest => solos rest
  end.
Fixpoint pairs xs :=
  match xs with
  | [] => 0
  | (Pair | FilePair) :: rest => S (pairs rest)
  | _ :: rest => pairs rest
  end.
Definition elapsed := fold_right Nat.add 0.
Definition over limit times := length (filter (Nat.ltb limit) times).

Section Costs.
Variables a b c : nat. (* file, volume and pair service times *)
Definition volume t :=
  match t with Volume => b | FileVolume => a+b | Pair => c | FilePair => a+c end.

(* Age of the outstanding file write at the start of this turn. A volume
   decision with no further file reply adds no sample to the file stream. *)
Fixpoint files age xs :=
  match xs with
  | [] => []
  | Volume :: rest => files (age+b) rest
  | FileVolume :: rest => (age+a) :: files b rest
  | Pair :: rest => (age+c) :: files 0 rest
  | FilePair :: rest => (age+a) :: c :: files 0 rest
  end.

Lemma file_bound xs age :
  length (files age xs) = solos xs + pairs xs /\
  solos xs * a + pairs xs * c <= elapsed (files age xs).
Proof.
  revert age. unfold elapsed. induction xs as [|t xs IH];
    intro age; [simpl; lia|].
  pose proof (IH b). pose proof (IH 0). specialize (IH (age+b)).
  destruct t; simpl; lia.
Qed.

Lemma volume_time xs : pairs xs <= length xs /\
  elapsed (map volume xs) = solos xs * a + pairs xs * c + (length xs - pairs xs) * b.
Proof.
  assert (T : pairs xs <= length xs /\ elapsed (map volume xs) + pairs xs * b =
              solos xs * a + pairs xs * c + length xs * b).
  { unfold elapsed. induction xs as [|[] xs IH]; simpl; lia. }
  destruct T as [H E]. split; [exact H|].
  rewrite Nat.mul_sub_distr_r. pose proof (Nat.mul_le_mono_r _ _ b H). lia.
Qed.

Variables lf lv : nat.
Hypotheses (file_ok : a <= lf) (pair_file_ok : c <= lf) (volume_ok : b <= lv)
           (pair_cost : b <= c) (skip_slow : lv < a+b).

Lemma slow_bound xs :
  solos xs <= over lv (map volume xs) /\
  (lv < c -> pairs xs <= over lv (map volume xs)).
Proof.
  unfold over. induction xs as [|t xs IH]; [simpl; lia|].
  destruct t; simpl; repeat match goal with
  | |- context [lv <? ?x] => destruct (Nat.ltb_spec lv x); simpl
  end; lia.
Qed.

(* Give each file-only decision a distinct pair. This avoids making any
   file request wait behind volume-only work and overlaps volume misses. *)
Definition plan s p v := repeat FilePair s ++ repeat Pair p ++ repeat Volume v.
Lemma realize s p v :
  let xs := plan s p v in
  length xs = s+p+v /\ solos xs = s /\ pairs xs = s+p /\
  elapsed (files 0 xs) = s*a + (s+p)*c /\ over lf (files 0 xs) = 0 /\
  over lv (map volume xs) = s + (if lv <? c then p else 0).
Proof.
  assert (tail : forall n age, files age (repeat Volume n) = []).
  { induction n; intro age; simpl; auto. }
  cbv zeta. unfold plan, elapsed, over.
  induction s as [|s IH]; [induction p as [|p IH]; [induction v as [|v IH]|]|];
    simpl in *; rewrite ?tail; repeat match goal with
    | |- context [?l <? ?x] => destruct (Nat.ltb_spec l x); simpl in *
    end; lia.
Qed.

(* Allow at most mf and mv samples strictly over their respective limits.
   The shorter stream has at least twice as many writes as the volume's
   miss allowance, so any feasible split has enough pairs for the plan. *)
Theorem exact s p n mf mv df dv : 2*mv <= s+p ->
  (exists xs, length xs = n /\ solos xs = s /\ pairs xs = p /\
    elapsed (files 0 xs) <= df /\ elapsed (map volume xs) <= dv /\
    over lf (files 0 xs) <= mf /\ over lv (map volume xs) <= mv) <->
  p <= n /\ s*a+p*c <= df /\ s*a+p*c+(n-p)*b <= dv /\
  s <= mv /\ (lv < c -> p <= mv).
Proof.
  intro H. split.
  - intros [xs [<- [<- [<- checks]]]]. pose proof (file_bound xs 0).
    pose proof (volume_time xs). pose proof (slow_bound xs). lia.
  - intros checks. exists (plan s (p-s) (n-p)).
    pose proof (realize s (p-s) (n-p)) as R. cbv zeta in R.
    replace (s+(p-s)) with p in R by lia.
    pose proof (volume_time (plan s (p-s) (n-p))) as T.
    destruct R as [L [S [P R]]]. replace (p+(n-p)) with n in L by lia.
    rewrite L, S, P in T. destruct (Nat.ltb_spec lv c); lia.
Qed.
End Costs.
Print Assumptions exact.
End SerialPair.

Module PacedFold.
(* One serial offer per period. After the ordinary file work, slack slots
   remain per period. Begin a cycle with a fold of the previous full prefix.
   A slot can instead serve one ready, independent volume operation. No
   pairing, dispatch gap, partial slot or overlap on this lane. *)
Section Lane.
Variable slack : nat.

(* The first file starts behind by [due] slots, including the fold. Each
   element records both lateness at reply and room until the next offer.
   Equality with the next offer is on time. *)
Fixpoint periods (n due : nat) : list (nat * nat) :=
  match n with
  | 0 => []
  | S k => (due - slack, slack - due) :: periods k (due - slack)
  end.
Definition late (xs : list (nat * nat)) :=
  length (filter (fun t => 0 <? fst t) xs).
Definition room (xs : list (nat * nat)) := fold_right (fun t r => snd t + r) 0 xs.
Definition pending due (xs : list (nat * nat)) := fold_left (fun _ t => fst t) xs due.

Theorem one_cycle n due :
  pending due (periods n due) = due - n * slack /\
  room (periods n due) = n * slack - due.
Proof.
  revert due. induction n as [|k IH]; intro due; [simpl; lia|].
  specialize (IH (due - slack)). unfold room, pending in *. simpl. lia.
Qed.

Theorem miss_limit n due m : late (periods n due) <= m <->
  n <= m \/ due <= S m * slack.
Proof.
  unfold late. revert due m. induction n as [|k IH]; intros due m; [simpl; lia|].
  cbn [periods filter fst].
  specialize (IH (due - slack) (Nat.pred m)).
  destruct (Nat.ltb_spec 0 (due - slack)); destruct m; simpl in *; lia.
Qed.

(* Repeating an overloaded cycle cannot hide its unfinished work by
   changing the phase at which measurement stops. *)
Fixpoint debt (k h rounds : nat) :=
  match rounds with
  | 0 => 0
  | S r => let due := debt k h r + h in pending due (periods k due)
  end.

Theorem carry k h rounds : debt k h rounds = rounds * (h - k * slack).
Proof.
  induction rounds as [|r IH]; [reflexivity|].
  cbn [debt]. rewrite (proj1 (one_cycle _ _)), IH, Nat.mul_succ_l.
  destruct (Nat.le_gt_cases h (k * slack)); [replace (h - k * slack) with 0 by lia;
    rewrite Nat.mul_0_r|]; lia.
Qed.

(* At equal debt, every complete cycle has the same slack. *)
Theorem fits k h rounds allowed volume : 0 < rounds ->
  (debt k h rounds = 0 /\ rounds * late (periods k h) <= allowed /\
   volume <= rounds * room (periods k h)) <->
  (h <= k * slack /\ (k <= allowed / rounds \/ h <= S (allowed / rounds) * slack) /\
   volume + rounds * h <= rounds * (k * slack)).
Proof.
  intro R. rewrite carry, (proj2 (one_cycle _ _)).
  assert (bound : forall x, rounds * x <= allowed <-> x <= allowed / rounds).
  { intro x. split; [apply Nat.div_le_lower_bound; lia|].
    intro L. pose proof (Nat.div_mod allowed rounds ltac:(lia)). nia. }
  rewrite bound, miss_limit. split.
  - intros (D & M & V). apply Nat.eq_mul_0 in D. split; [lia|].
    split; [exact M|]. rewrite Nat.mul_sub_distr_l in V. nia.
  - intros (H & M & V). rewrite Nat.mul_sub_distr_l. repeat split; try nia.
Qed.
End Lane.
Print Assumptions one_cycle.
Print Assumptions miss_limit.
Print Assumptions carry.
Print Assumptions fits.
End PacedFold.

Module LocalRemoval.

(* This screen applies only when all other work, overlap, and boundaries
   stay fixed. [ceiling] is the most elapsed time the change can remove,
   not a sum of overlapping worker times. *)
Theorem meets_budget_only_if_ceiling_covers_gap elapsed saved ceiling budget :
  saved <= ceiling -> elapsed - saved <= budget -> elapsed <= budget + ceiling.
Proof. lia. Qed.

Print Assumptions meets_budget_only_if_ceiling_covers_gap.
End LocalRemoval.
