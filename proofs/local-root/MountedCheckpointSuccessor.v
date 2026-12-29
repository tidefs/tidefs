(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* The opening group owns new dirty projections. The selected candidate
   contains only the predecessor's versions; no success or failure of its
   selector can remove or pay for an admitted successor. *)
Record Epoch := Group { tag : nat; claims : nat; dirty : nat }.
Record Pair := Split { frozen : Epoch; growing : Epoch }.
Definition open g := Split g (Group (S (tag g)) 0 0).
Definition add p n := let g := growing p in
  Split (frozen p) (Group (tag g) (claims g + n) (S (dirty g))).
Definition funded p cap := claims (frozen p) + claims (growing p) <= cap.
Definition finish (p : Pair) (observed : nat) (selected checked : bool) :=
  if (observed =? tag (frozen p)) && selected && checked
  then Some (growing p) else None.
Theorem successor_preserves_cut p n : frozen (add p n) = frozen p.
Proof. reflexivity. Qed.
Theorem only_selected p observed a b g : finish p observed a b = Some g ->
  observed = tag (frozen p) /\ a = true /\ b = true /\ g = growing p.
Proof. unfold finish. destruct (_ && _ && _) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. rewrite Nat.eqb_eq in E.
  intros H. inversion H. intuition. Qed.
Theorem no_spend_through_join p n cap :
  claims (frozen p) + claims (growing p) + n <= cap ->
  funded (add p n) cap /\ claims (growing (add p n)) = claims (growing p) + n.
Proof. unfold funded, add. cbn. lia. Qed.
Theorem no_successor_ack p n : tag (growing p) <> tag (frozen p) ->
  finish (add p n) (tag (growing p)) true true = None.
Proof. intros H. unfold finish. cbn. rewrite (proj2 (Nat.eqb_neq _ _) H). reflexivity. Qed.
Print Assumptions only_selected.
Print Assumptions no_spend_through_join.

(* The original mounted group owns the selected tuple. The younger group
   owns an overlay and undo based on that tuple, not on the old import.
   A selected group no longer needs a second staged publication allowance. *)
Section MountedCut.
  Context {Image : Type}.
  Definition replay_cut (selected : Image) (later : option Image) :=
    (selected, match later with Some b => b | None => selected end, selected).

  Theorem join_keeps_live_and_rollback_bases (a b : Image) :
    replay_cut a (Some b) = (a, b, a).
  Proof. reflexivity. Qed.

  Theorem join_without_overwrite_is_clean (a : Image) :
    replay_cut a None = (a, a, a).
  Proof. reflexivity. Qed.
End MountedCut.

(* Snapshot the newly selected capacity before reinstating the transient
   bytes. Saturation is not reversible and cannot derive the undo image. *)
Theorem restore_successor_capacity selected pending total :
  selected + pending <= total ->
  Nat.min total (selected + pending) = selected + pending /\
  selected + pending - pending = selected.
Proof. intros H. split; [apply Nat.min_r; exact H | lia]. Qed.

Theorem successor_price_after_converted_cut free draw peers fixed roots old new work :
  draw + peers + fixed + roots * Nat.max old new + work <= free ->
  draw + peers + fixed + roots * old + work <= free /\
  draw + peers + fixed + roots * new + work <= free.
Proof.
  intros E. split.
  - pose proof (Nat.mul_le_mono_l _ _ roots (Nat.le_max_l old new)). lia.
  - pose proof (Nat.mul_le_mono_l _ _ roots (Nat.le_max_r old new)). lia.
Qed.
Print Assumptions join_keeps_live_and_rollback_bases.
Print Assumptions restore_successor_capacity.
Print Assumptions successor_price_after_converted_cut.

(* Bound all possible predecessors of the unchanged EOF. An aligned
   minimum-grain unit pays payload, framing, receipt and row growth. A
   covered repeat spends no more. No physical coordinate is inferred. *)
Definition file_grant root manifest units unit := root + manifest + 2 * (units * unit).
Theorem full_file_grant root manifest units unit old new migration replacement :
  old <= manifest -> new <= units * unit -> migration <= units * unit ->
  replacement <= new -> root + old + migration + replacement <= file_grant root manifest units unit.
Proof. unfold file_grant. lia. Qed.
Theorem bounded_subrange start len size units grain :
  start + len <= size -> size <= units * grain -> len <= units * grain.
Proof. lia. Qed.
Print Assumptions bounded_subrange.

(* Only a verified predecessor can turn a deferred grant into a grain.
   A repeated whole overwrite keeps the grant, not a second payment. *)
Definition resolve_grain (known observed : option nat) :=
  match observed with
  | None => None
  | Some actual => match known with
    | None => Some actual
    | Some expected => if expected =? actual then Some actual else None
    end
  end.

Theorem no_guessed_grain known observed g :
  resolve_grain known observed = Some g -> observed = Some g.
Proof.
  destruct observed as [a|]; cbn; try discriminate.
  destruct known as [k|]; cbn; [destruct (k =? a) |]; auto; discriminate.
Qed.
Print Assumptions full_file_grant.
Print Assumptions no_guessed_grain.

(* The adapter takes its own finite snapshot before asking the publisher
   to sync. Directory sync protects its real handle; SYNCFS protects all
   captured ranges. The Pool separately protects its publication closure. *)
Module CarrierCut.
Inductive scope := File (id : nat) | Directory (id : nat) | Mount.
Definition ticket := nat -> bool.
Definition covers s (t : ticket) inode :=
  match s with File id | Directory id => id =? inode | Mount => t inode end.
Definition can_enter s (t protected : ticket) inode :=
  negb (covers s t inode || protected inode).
Definition residual s t (old : ticket) acknowledged inode :=
  old inode && negb (acknowledged && covers s t inode).
Theorem disjoint_reply s t p i dirty status :
  can_enter s t p i = true -> residual s t dirty status i = dirty i /\ p i = false.
Proof.
  unfold can_enter, residual. rewrite negb_true_iff, orb_false_iff.
  intros [H Hp]. rewrite H, andb_false_r. simpl. rewrite andb_true_r. auto.
Qed.
Theorem failed_ack_retires_nothing s t d i : residual s t d false i = d i.
Proof. unfold residual. simpl. apply andb_true_r. Qed.
Theorem late_write_not_in_mount t p i :
  can_enter Mount t p i = true -> t i = false.
Proof. unfold can_enter, covers. rewrite negb_true_iff, orb_false_iff. tauto. Qed.
Print Assumptions disjoint_reply.
Print Assumptions failed_ack_retires_nothing.
Print Assumptions late_write_not_in_mount.
End CarrierCut.

Module DatasetBinding.
(* Attached filesystems swap under one owner mutex. The same number in
   two inode tables is not a transferable lease or a completion key. *)
Definition bound (selected current : nat) (same_op : bool) :=
  Nat.eqb selected current && same_op.
Lemma rightful_join selected current same_op :
  bound selected current same_op = true -> selected = current /\ same_op = true.
Proof.
  unfold bound. rewrite Bool.andb_true_iff, Nat.eqb_eq. auto.
Qed.
Print Assumptions rightful_join.
End DatasetBinding.

Module AccessSuccessor.
(* A read timestamp is neither new content nor evidence that a root has
   been selected. It may dirty metadata only in the open group. *)
Record frontier := { sealed : nat; current : nat; hint : bool; due : bool }.
Definition access f (admitted : bool) t :=
  if admitted then {| sealed := sealed f; current := t; hint := false; due := true |} else f.
Definition settle f := (sealed f, if due f then Some (current f) else None).
Lemma reply_does_not_change_cut f t :
  settle (access f true t) = (sealed f, Some t).
Proof. reflexivity. Qed.
Lemma no_lost_force f t : hint (access f false t) = hint f.
Proof. reflexivity. Qed.
Lemma retry_not_an_access f t : access f false t = f.
Proof. reflexivity. Qed.
Lemma newer_visible f t u : access (access f true t) true u = access f true u.
Proof. reflexivity. Qed.
Print Assumptions reply_does_not_change_cut.
Print Assumptions no_lost_force.
Print Assumptions retry_not_an_access.
Print Assumptions newer_visible.
(* The data undo image cannot roll back an independently visible read. *)
Definition rollback (data_base : nat) f :=
  if due f then current f else data_base.
Lemma undo_preserves_read f t data_base : rollback data_base (access f true t) = t.
Proof. reflexivity. Qed.
Print Assumptions undo_preserves_read.
End AccessSuccessor.

(* The recovered obligation is not a waiter count. Only the exact posted
   pressure flight can stand in for the pre-WRITE rescue, and even then
   only the usual funded successor may change the next group. *)
Section PressureSuccessor.
  Record PressureCut := Pressure {
    mounted_id : nat; open_group : nat; owed : option nat;
    posted_force : option (nat * nat); live_turn : bool
  }.
  Definition force_in_flight c g :=
    match posted_force c with
    | Some (d,k) => live_turn c && (mounted_id c =? d) && (g =? k) &&
                    (open_group c =? S g)
    | None => false
    end.
  Definition overlap c eligible p cost :=
    match owed c with
    | Some g => if force_in_flight c g && eligible then Some (add p cost) else None
    | None => None (* ordinary admission is a separate branch *)
    end.
  Lemma pressure_successor_exact c ok p n q : overlap c ok p n = Some q ->
    exists g, owed c = Some g /\ posted_force c = Some (mounted_id c,g) /\
      live_turn c = true /\ open_group c = S g /\ ok = true /\ frozen q = frozen p.
  Proof.
    unfold overlap, force_in_flight.
    destruct (owed c) as [g|] eqn:H; try discriminate.
    destruct (posted_force c) as [[d k]|] eqn:J; try discriminate.
    destruct (live_turn c && (mounted_id c =? d) && (g =? k) &&
              (open_group c =? S g) && ok) eqn:E; try discriminate.
    repeat rewrite andb_true_iff in E. repeat rewrite Nat.eqb_eq in E.
    intros K. inversion K; subst. exists g. intuition congruence.
  Qed.
  Lemma vanished_waiter_still_owes d g p n :
    overlap (Pressure d g (Some g) None true) true p n = None.
  Proof. reflexivity. Qed.
  Lemma live_pressure_keeps_debt d g p n :
    let c := Pressure d (S g) (Some g) (Some (d,g)) true in
    overlap c true p n = Some (add p n) /\ owed c = Some g.
  Proof. cbn. repeat rewrite Nat.eqb_refl. split; reflexivity. Qed.
  Print Assumptions pressure_successor_exact.
  Print Assumptions vanished_waiter_still_owes.
  Print Assumptions live_pressure_keeps_debt.
End PressureSuccessor.

(* A selector moves a closed set of versions. Moving an inode also moves
   its waiters and accounting, without guessing how many writes or time
   updates each request induced. The projection is volatile until selected. *)
From Stdlib Require Import List.
Module FilePartition.
Section Groups.
Record row := Row { id : nat; charge : nat; version : nat }.
Variable late : nat -> bool.
Definition belongs r := late (id r).
Definition bill := fold_right (fun r n => charge r + n) 0.
Theorem conservation (rows : list row) :
  bill (filter belongs rows) + bill (filter (fun r => negb (belongs r)) rows) = bill rows.
Proof. induction rows as [|r rows IH]; simpl; [reflexivity|].
  destruct (belongs r); simpl; lia. Qed.
Theorem no_split_waiter (rows : list row) a b :
  In a (filter belongs rows) -> In b (filter (fun r => negb (belongs r)) rows) ->
  id a <> id b.
Proof.
  rewrite !filter_In. unfold belongs. intros [_ A] [_ B] E.
  rewrite <- E, A in B. discriminate.
Qed.
Theorem selected_covers_only_ready rows through :
  (forall r, In r rows -> belongs r = false -> version r <= through) ->
  Forall (fun r => version r <= through) (filter (fun r => negb (belongs r)) rows).
Proof.
  intros H. apply Forall_forall. intros r Hr. apply filter_In in Hr as [R B].
  apply negb_true_iff in B. auto.
Qed.
End Groups.
Print Assumptions conservation.
Print Assumptions no_split_waiter.
End FilePartition.

(* Pool availability is resampled by the mounted authority at selection.
   Keeping the old sample on just one side of the join breaks the next
   decomposition even if no user-visible counter is lost. *)
Module SelectedCapacity.
Definition add (base : nat * nat) (bytes : nat) := (fst base + bytes, snd base).
Definition rebase (base : nat * nat) (sample : nat) := (fst base, sample).
Theorem next_partition base sample kept spent :
  rebase (add base (kept + spent)) sample =
  add (add (rebase base sample) spent) kept.
Proof. unfold add, rebase. simpl. f_equal. lia. Qed.
Theorem stale_undo_rejects base sample bytes :
  snd base <> sample -> rebase (add base bytes) sample <> add base bytes.
Proof. unfold add, rebase. simpl. intros H E. inversion E. congruence. Qed.
Print Assumptions next_partition.
Print Assumptions stale_undo_rejects.
End SelectedCapacity.
