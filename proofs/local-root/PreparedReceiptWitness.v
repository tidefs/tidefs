(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Authenticated choices for two adjacent generations in one member. The
   witness occupies a third disjoint sector. Observations cannot manufacture
   another valid choice. Missing includes unreadable and torn writes. The
   concrete opener must still check member identity, generation and birth. *)
Inductive copy := Missing | Old | New.
Inductive decision := KeepOld | SelectNew | Refuse.

Definition chosen a b witness :=
  match a, b with
  | New, _ | _, New => SelectNew
  | Old, _ | _, Old => KeepOld
  | Missing, Missing =>
      match witness with
      | Missing => Refuse | Old => KeepOld | New => SelectNew
      end
  end.

Definition check_read (available : decision) (old_exact new_exact : bool) :=
  match available with
  | KeepOld => if old_exact then KeepOld else Refuse
  | SelectNew => if new_exact then SelectNew else Refuse
  | Refuse => Refuse
  end.

Definition recover a b witness old_exact new_exact :=
  check_read (chosen a b witness) old_exact new_exact.

(* Before activation writes, the two selected copies are stable. A new
   witness may precede the prepare barrier or even the prepared body. One
   independent old-copy loss cannot turn an append into a publication. *)
Theorem prepare_does_not_select witness new_exact :
  recover Old Old witness true new_exact = KeepOld /\
  recover Missing Old witness true new_exact = KeepOld /\
  recover Old Missing witness true new_exact = KeepOld.
Proof. repeat split. Qed.

(* Activation may tear either or both selected sectors. Retained old
   copies can keep the predecessor, but after the first barrier the
   new witness survives even if both activation writes tear. With exact
   old and new preparations, a crash in this phase need not refuse. *)
Theorem activation_cut_keeps_an_exact_choice a b :
  recover a b New true true <> Refuse.
Proof. now destruct a, b. Qed.

Theorem both_activation_writes_torn_recover_verified_prepare old_exact :
  recover Missing Missing New old_exact true = SelectNew /\
  recover Missing Missing New old_exact false = Refuse.
Proof. split; reflexivity. Qed.

Theorem authenticated_new_normal_copy_never_falls_back a witness old_exact :
  recover New a witness old_exact false = Refuse /\
  recover a New witness old_exact false = Refuse.
Proof. now destruct a. Qed.

(* Ack requires the new witness, both selected copies, and the post-barrier
   readbacks. Loss erases copies but does not restore authenticated old
   sectors. Erasing every witness gives refusal, not a stale checkpoint. *)
Definition after_loss lost := if lost : bool then Missing else New.

Theorem after_ack_never_reopen_old lost_a lost_b lost_witness old_exact new_exact :
  recover (after_loss lost_a) (after_loss lost_b) (after_loss lost_witness)
    old_exact new_exact <> KeepOld.
Proof. now destruct lost_a, lost_b, lost_witness, new_exact. Qed.

Theorem after_ack_any_surviving_choice_selects_exact_successor lost_a lost_b lost_witness old_exact :
  negb (lost_a && lost_b && lost_witness) = true ->
  recover (after_loss lost_a) (after_loss lost_b) (after_loss lost_witness)
    old_exact true = SelectNew.
Proof. now destruct lost_a, lost_b, lost_witness. Qed.

Theorem after_ack_loss_of_all_choices_refuses old_exact new_exact :
  recover Missing Missing Missing old_exact new_exact = Refuse.
Proof. reflexivity. Qed.

(* Before phase two, a new choice takes effect only at the retained
   selector pair, not in this certificate. The owner must see an exact,
   durable prepare on both members before issuing either activation. *)
Definition may_activate seal_a seal_b exact_a exact_b witness_a witness_b :=
  seal_a && seal_b && exact_a && exact_b && witness_a && witness_b.

Theorem any_activation_requires_both_durable_prefixes and_witness_a and_witness_b sa sb ea eb :
  may_activate sa sb ea eb and_witness_a and_witness_b = true ->
  sa = true /\ sb = true /\ ea = true /\ eb = true /\
  and_witness_a = true /\ and_witness_b = true.
Proof.
  unfold may_activate. intros H.
  apply andb_true_iff in H as [H WB].
  apply andb_true_iff in H as [H WA].
  apply andb_true_iff in H as [H EB].
  apply andb_true_iff in H as [H EA].
  apply andb_true_iff in H as [SA SB].
  repeat split; assumption.
Qed.

(* A surviving member can decide using its own three choices. When both
   members are present, an activation anywhere requires the exact same
   successor (or exact prepared successor and parent) across the roster. *)
Definition roster (left right : decision) (same_successor left_exact right_exact : bool) :=
  match left, right with
  | Refuse, _ | _, Refuse => Refuse
  | KeepOld, KeepOld => KeepOld
  | _, _ => if same_successor && left_exact && right_exact then SelectNew else Refuse
  end.

Theorem lost_lagging_prepare_refuses right same left_exact :
  roster SelectNew right same left_exact false = Refuse.
Proof. destruct right; unfold roster; now rewrite ?andb_false_r. Qed.

Theorem torn_activation_with_exact_peer_parent_recovers :
  roster (recover Missing Missing New true true) KeepOld true true true = SelectNew.
Proof. reflexivity. Qed.

(* State the limits: dual unrelated selector loss during preparation
   looks like two torn selector writes after preparation. In both cases
   an exact new prepare is sufficient for recovery, not proof of an ack.
   If stale authenticated sectors can reappear, no recovery rule over
   these three observations distinguishes prepare from such rollback. *)
Theorem no_witness_means_no_choice_during_a_double_tear old_exact new_exact :
  recover Missing Missing Missing old_exact new_exact = Refuse.
Proof. reflexivity. Qed.

(* A successful path that leaves an old witness cannot safely use it for
   double loss. All activation callers must update the witness, not only
   the bounded caller that can combine its write with the prepare sync. *)
Theorem old_witness_cannot_be_reused_after_ack old_exact :
  recover Missing Missing Old old_exact true =
    if old_exact then KeepOld else Refuse.
Proof. reflexivity. Qed.

(* If recovery has only the witness, a repair changes no witness sector
   and writes only the exact choice it already recovered and authenticated. *)
Inductive repaired := RepairTorn | RepairExact.
Definition repaired_copy repair :=
  match repair with RepairTorn => Missing | RepairExact => New end.

Theorem interrupted_repair_from_exact_witness first second :
  recover (repaired_copy first) (repaired_copy second) New true true = SelectNew.
Proof. now destruct first, second. Qed.

(* Neither the witness nor the ordinary copies alone justify an ack. The
   bounded publisher reads the witness after prepare and again after the
   next barrier, just as it verifies both newly written selection copies. *)
Definition may_ack prepared next_synced new_a new_b new_witness :=
  prepared && next_synced && new_a && new_b && new_witness.

Theorem ack_needs_the_new_witness_and_both_selectors p sync a b w :
  may_ack p sync a b w = true -> p = true /\ sync = true /\
    a = true /\ b = true /\ w = true.
Proof.
  unfold may_ack; intros H.
  apply andb_true_iff in H as [H W].
  apply andb_true_iff in H as [H B].
  apply andb_true_iff in H as [H A].
  apply andb_true_iff in H as [P S].
  repeat split; assumption.
Qed.

Print Assumptions prepare_does_not_select.
Print Assumptions activation_cut_keeps_an_exact_choice.
Print Assumptions both_activation_writes_torn_recover_verified_prepare.
Print Assumptions authenticated_new_normal_copy_never_falls_back.
Print Assumptions after_ack_never_reopen_old.
Print Assumptions after_ack_any_surviving_choice_selects_exact_successor.
Print Assumptions after_ack_loss_of_all_choices_refuses.
Print Assumptions any_activation_requires_both_durable_prefixes.
Print Assumptions lost_lagging_prepare_refuses.
Print Assumptions torn_activation_with_exact_peer_parent_recovers.
Print Assumptions old_witness_cannot_be_reused_after_ack.
Print Assumptions interrupted_repair_from_exact_witness.
Print Assumptions ack_needs_the_new_witness_and_both_selectors.

(* Generalize beyond adjacent, nonconflicting authenticated choices. The
   concrete codec authenticates the complete member identity and bytes, and
   uses checked addition (never modulo wrap) to establish adjacency. *)
From Stdlib Require Import Arith.PeanoNat.

Record exact_choice := ExactChoice {
  generation : nat;
  birth : nat
}.

Definition same_choice (a b : exact_choice) :=
  Nat.eqb (generation a) (generation b) && Nat.eqb (birth a) (birth b).

Definition select_normals (a b w : option exact_choice) :=
  match a, b with
  | None, None => w
  | Some x, None | None, Some x => Some x
  | Some x, Some y =>
      if same_choice x y then Some x
      else if Nat.eqb (S (generation x)) (generation y) then Some y
      else if Nat.eqb (S (generation y)) (generation x) then Some x
      else None
  end.

Definition compatible (x w : exact_choice) :=
  same_choice x w || Nat.eqb (S (generation x)) (generation w) ||
    Nat.eqb (S (generation w)) (generation x).

Definition select_exact a b w :=
  match select_normals a b w, w with
  | Some x, Some y => if compatible x y then Some x else None
  | x, None => x
  | None, _ => None
  end.

Theorem witness_cannot_select_over_an_intact_normal x w :
  select_exact (Some x) None w = Some x \/ select_exact (Some x) None w = None.
Proof.
  destruct w as [w|].
  - change ((if compatible x w then Some x else None) = Some x \/
      (if compatible x w then Some x else None) = None).
    destruct (compatible x w); auto.
  - now left.
Qed.

Theorem conflicting_same_generation_refuses new_gen old_birth new_birth w :
  old_birth <> new_birth ->
  select_exact (Some (ExactChoice new_gen old_birth))
    (Some (ExactChoice new_gen new_birth)) w = None.
Proof.
  intro H. unfold select_exact, select_normals, same_choice.
  cbn [generation birth]. rewrite Nat.eqb_refl. apply Nat.eqb_neq in H. rewrite H.
  cbn [andb].
  assert (Nat.eqb (S new_gen) new_gen = false) as E.
  { apply Nat.eqb_neq. apply Nat.neq_succ_diag_l. }
  rewrite E. now destruct w.
Qed.

Theorem witness_can_recover_when_both_normals_missing w :
  select_exact None None (Some w) = Some w.
Proof.
  unfold select_exact, select_normals, compatible, same_choice.
  now rewrite !Nat.eqb_refl.
Qed.

Print Assumptions witness_cannot_select_over_an_intact_normal.
Print Assumptions conflicting_same_generation_refuses.
Print Assumptions witness_can_recover_when_both_normals_missing.

(* The framing scan locates the selected birth; the exact reader compares
   both the complete record and the selected birth digest. These predicates
   include the position and identity checks. An alternate record is not an
   input to this step, even if it is independently valid. *)
Definition admit_exact_birth {A : Type} (wanted : exact_choice)
    (record : option (exact_choice * A)) (verified : bool) : option A :=
  match record with
  | Some (observed, payload) =>
      if same_choice wanted observed && verified then Some payload else None
  | None => None
  end.

Theorem unverified_selected_birth_cannot_admit {A : Type} wanted
    (record : option (exact_choice * A)) :
  admit_exact_birth wanted record false = None.
Proof.
  destruct record as [[observed payload]|]; [ | reflexivity ].
  unfold admit_exact_birth. now destruct (same_choice wanted observed).
Qed.

Theorem admission_requires_the_selected_birth {A : Type} wanted record verified (payload : A) :
  admit_exact_birth wanted record verified = Some payload ->
  exists observed, record = Some (observed, payload) /\
      same_choice wanted observed = true /\ verified = true.
Proof.
  destruct record as [[observed bytes]|]; [ | discriminate ].
  unfold admit_exact_birth.
  destruct (same_choice wanted observed) eqn:E, verified; try discriminate.
  intros H; inversion H; subst. now exists observed.
Qed.

Print Assumptions unverified_selected_birth_cannot_admit.
Print Assumptions admission_requires_the_selected_birth.

(* The shared mounted mirror still has an independent published reclaim
   row on each member. Reuse the same prepare barrier, but do not grant
   activation if a row failed exact readback. The last Pool drain still
   finishes the handoff after both local activations. A flag represents a
   successful real barrier followed by the corresponding exact readback. *)
Definition may_activate_mounted la lb pa pb wa wb handoff_a handoff_b :=
  may_activate la lb pa pb wa wb && handoff_a && handoff_b.

Theorem mounted_activation_requires_both_exact_durable_handoffs
    la lb pa pb wa wb ha hb :
  may_activate_mounted la lb pa pb wa wb ha hb = true ->
  may_activate la lb pa pb wa wb = true /\ ha = true /\ hb = true.
Proof.
  unfold may_activate_mounted. rewrite !andb_true_iff. tauto.
Qed.

Definition may_ack_mounted prepared left_activated right_activated drained :=
  prepared && left_activated && right_activated && drained.

Theorem mounted_ack_preserves_both_activations_and_final_drain p l r drain :
  may_ack_mounted p l r drain = true ->
  p = true /\ l = true /\ r = true /\ drain = true.
Proof.
  unfold may_ack_mounted. rewrite !andb_true_iff. tauto.
Qed.

Print Assumptions mounted_activation_requires_both_exact_durable_handoffs.
Print Assumptions mounted_ack_preserves_both_activations_and_final_drain.

(* Native read-only admission of a hidden root without a next witness.
   Both normals and the witness must name the same elected birth. The
   bounded inventory or genesis scan has already settled; this is not a
   repair path for a split raw span, nor a new rule for serial replay. The
   tested pair represents unique adjacency and verified selected receipt,
   exact root length and digest. Graph checks remain the caller's duty. *)
Definition hidden_without_prepare writing settled inventory a b w selected
    exact_pair exact_dependencies :=
  negb writing && settled && inventory &&
  (match a, b, w with
   | Some x, Some y, Some z =>
       same_choice x selected && same_choice y selected && same_choice z selected
   | _, _, _ => false
   end) && exact_pair && exact_dependencies.

Theorem hidden_unprepared_root_is_read_only s i a b w selected pair deps :
  hidden_without_prepare true s i a b w selected pair deps = false.
Proof. reflexivity. Qed.

Theorem hidden_unprepared_root_requires_all_exact_evidence
    wr s i a b w (selected : exact_choice) pair deps :
  hidden_without_prepare wr s i a b w selected pair deps = true ->
  wr = false /\ s = true /\ i = true /\ a = Some selected /\
  b = Some selected /\ w = Some selected /\ pair = true /\ deps = true.
Proof.
  assert (same_is_exact : forall a b, same_choice a b = true -> a = b).
  { intros [ag ab] [bg bb]. unfold same_choice; simpl.
    rewrite andb_true_iff, !Nat.eqb_eq; intros [-> ->]; reflexivity. }
  unfold hidden_without_prepare. intro H.
  repeat rewrite andb_true_iff in H.
  destruct H as [[[[[Hwr Hs] Hi] Hr] Hp] Hd].
  apply negb_true_iff in Hwr.
  destruct a as [x|], b as [y|], w as [z|]; try discriminate.
  repeat rewrite andb_true_iff in Hr.
  destruct Hr as [[Hx Hy] Hz].
  apply same_is_exact in Hx, Hy, Hz. now subst.
Qed.

Theorem exact_old_rail_admits_its_hidden_root old :
  hidden_without_prepare false true true (Some old) (Some old) (Some old)
    old true true = true.
Proof. destruct old; unfold hidden_without_prepare, same_choice; simpl.
  now rewrite !Nat.eqb_refl. Qed.

Theorem hidden_unprepared_never_substitutes_for_damaged_pair
    wr s i a b w selected deps :
  hidden_without_prepare wr s i a b w selected false deps = false.
Proof.
  unfold hidden_without_prepare. now rewrite andb_false_r.
Qed.

Print Assumptions hidden_unprepared_root_is_read_only.
Print Assumptions hidden_unprepared_root_requires_all_exact_evidence.
Print Assumptions exact_old_rail_admits_its_hidden_root.
Print Assumptions hidden_unprepared_never_substitutes_for_damaged_pair.
