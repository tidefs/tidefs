(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The adapter supplies the live handle generation. The owner withdraws a
   view before changing its logical authority; a physical pin prevents reuse
   independently. An error on the transport is not exact terminal evidence. *)
Record binding := Bind { handle : nat; generation : nat }.
Definition same (a b : binding) :=
  (handle a =? handle b) && (generation a =? generation b).

Definition may_deliver (expected actual : binding)
    (current_view verified live : bool) :=
  (((same expected actual && current_view) && verified) && live).

Theorem no_stale_or_cancelled_reply a b current verified live :
  may_deliver a b current verified live = true ->
  b = a /\ current = true /\ verified = true /\ live = true.
Proof.
  unfold may_deliver, same. rewrite !andb_true_iff, !Nat.eqb_eq.
  destruct a, b; simpl. intros [[[[H G] C] V] L]. subst. auto.
Qed.

Inductive pin := Released | Held | RetainedUntilImportEnds.
Definition retire_pin (submitted exact_terminal : bool) :=
  if submitted && negb exact_terminal then RetainedUntilImportEnds else Released.

Theorem lost_status_does_not_release :
  retire_pin true false = RetainedUntilImportEnds.
Proof. reflexivity. Qed.

Theorem exact_terminal_releases_even_without_reply :
  retire_pin true true = Released.
Proof. reflexivity. Qed.

Definition may_reuse p := match p with Released => true | _ => false end.
Theorem abandoned_read_blocks_in_import_reuse :
  may_reuse (retire_pin true false) = false.
Proof. reflexivity. Qed.

(* Resident entries are replaceable views, not open handles. A reader pins
   its view independently. Cached bytes remain bound to an exact raw birth
   and to the file view that selected it. *)
Definition can_replace (occupied active : bool) := negb (occupied && active).
Theorem an_open_but_idle_view_is_replaceable : can_replace true false = true.
Proof. reflexivity. Qed.

Theorem an_active_view_is_not_a_replacement_victim : can_replace true true = false.
Proof. reflexivity. Qed.

Definition same_frame (view birth selected_view selected_birth : nat) :=
  (view =? selected_view) && (birth =? selected_birth).

Theorem a_new_birth_cannot_reuse_a_cached_image view before after :
  before <> after -> same_frame view before view after = false.
Proof. intros H. apply Nat.eqb_neq in H. unfold same_frame. now rewrite H, Nat.eqb_refl. Qed.

Theorem a_replaced_view_cannot_reuse_a_cached_image before after birth :
  before <> after -> same_frame before birth after birth = false.
Proof. intros H. apply Nat.eqb_neq in H. unfold same_frame. now rewrite H. Qed.

(* A joiner observes a sticky wake set by the exact driver's terminal turn.
   Neither cancellation nor another joiner's observation resets it. *)
Definition observe_flight (terminal cancelled : bool) := terminal && negb cancelled.

Theorem cancelled_joiner_does_not_consume_a_live_joiners_result :
  observe_flight true true = false /\ observe_flight true false = true.
Proof. split; reflexivity. Qed.

Theorem no_joiner_observes_a_nonterminal_result cancelled :
  observe_flight false cancelled = false.
Proof. reflexivity. Qed.

(* A settled mirrored view requires both retained births and both host
   observations. The mate must name the same receipt and return the same
   bytes, even though only one image is retained for the reply. *)
Definition mirror_reply (healthy primary mate exact_births same_receipt same_bytes : bool) :=
  if healthy then
    primary && (mate && (exact_births && (same_receipt && same_bytes)))
  else false.

Theorem no_mirror_reply_from_one_member h primary births receipt bytes :
  mirror_reply h primary false births receipt bytes = false.
Proof. now destruct h, primary. Qed.

Theorem mirror_reply_needs_exact_selected_mate h p m births receipt bytes :
  mirror_reply h p m births receipt bytes = true ->
  h = true /\ p = true /\ m = true /\ births = true /\ receipt = true /\ bytes = true.
Proof.
  destruct h; [|discriminate]. unfold mirror_reply. rewrite !andb_true_iff. intuition.
Qed.

(* Reply admission includes stamp storage. A long range does not turn the
   last recorded birth into authority for all previous frames. A layout
   outside the member plan can be replanned before any byte is delivered;
   a failed frame or uncertain custody can never select that case. *)
Module RangeAssembly.
From Stdlib Require Import List Lia.
Definition covered (rows : list bool) slots :=
  (length rows <=? slots) && forallb (fun valid => valid) rows.
Theorem every_birth rows n : covered rows n = true ->
  length rows <= n /\ (forall v, In v rows -> v = true).
Proof. unfold covered. rewrite andb_true_iff, Nat.leb_le, forallb_forall. auto. Qed.
Inductive outcome := Unavailable | Fault | Bytes.
Definition may_replan outcome terminal delivered :=
  match outcome with Unavailable => terminal && negb delivered | _ => false end.
Theorem only_new_read o t d : may_replan o t d = true ->
  o = Unavailable /\ t = true /\ d = false.
Proof. destruct o,t,d; cbn; intuition discriminate. Qed.
Print Assumptions only_new_read.
Print Assumptions every_birth.
End RangeAssembly.

(* The destination of a composite read is already funded. Dirty bytes can
   be copied exactly once into the destination at capture; only the gap
   set, not any dirty allocation, has to survive member I/O. *)
Module CaptureCoverage.
Definition assemble (dirty : bool) (snapshot base : nat) :=
  if dirty then snapshot else base.
Theorem dirty_is_immutable old x y : assemble true old x = assemble true old y.
Proof. reflexivity. Qed.
Theorem only_fill_gaps d a b : assemble d a b = if d then a else b.
Proof. reflexivity. Qed.
Theorem gap_requires_evidence x y : assemble false x y = y.
Proof. reflexivity. Qed.
Print Assumptions dirty_is_immutable.
Print Assumptions only_fill_gaps.
Print Assumptions gap_requires_evidence.
End CaptureCoverage.

(* The mate is the only continuation that may reuse the primary's slot.
   Before issuing the first request reserve return space for its image.
   No in-flight record is uncharged when handed to a waiter or cache. *)
Module MateHandoff.
From Stdlib Require Import Arith Bool Lia.
Definition second exact released sequence :=
  if exact && released then Some (S sequence) else None.
Theorem no_duplicate_transfer e r n k :
  second e r n = Some k -> e = true /\ r = true /\ k = S n.
Proof. unfold second. destruct e,r; cbn; intros H; inversion H; auto. Qed.
Definition returned (resident : bool) n m := if resident then (n, S m) else (S n, m).
Theorem no_free_returns r n m :
  fst (returned r n m) + snd (returned r n m) = S (n + m).
Proof. destruct r; cbn; lia. Qed.
Print Assumptions no_duplicate_transfer.
Print Assumptions no_free_returns.
End MateHandoff.

(* One host transfer, not one authority. A singleton may have its whole
   leaf and manifest back-to-back. Bytes in the second range are opaque
   until the verified first range names their exact birth and receipt. *)
Module LeafRead.
Definition adjacent (base bytes next count stop cap : nat) :=
  (base + bytes =? next) && (next + count =? stop) && (bytes + count <=? cap).
Theorem charged_union a n b m z limit : adjacent a n b m z limit = true ->
  a + n = b /\ b + m = z /\ n + m <= limit.
Proof.
  unfold adjacent. rewrite !andb_true_iff, !Nat.eqb_eq, Nat.leb_le. tauto.
Qed.
Definition covers (wanted sampled gen paid : nat) (manifest leaf match_content : bool) :=
  manifest && (wanted =? sampled) && (gen =? paid) && leaf && match_content.
Definition expose (request actual : binding) (view live proof parent_now child_now : bool) :=
  may_deliver request actual view proof live && parent_now && child_now.
Theorem exact_double_check r a v l k k' g g' p c content pn cn :
  expose r a v l (covers k k' g g' p c content) pn cn = true ->
  a = r /\ v = true /\ l = true /\ k = k' /\ g = g' /\ p = true /\ c = true /\
  content = true /\ pn = true /\ cn = true.
Proof.
  unfold expose. rewrite !andb_true_iff. intros [[H A] B].
  apply no_stale_or_cancelled_reply in H. unfold covers in H.
  rewrite !andb_true_iff, !Nat.eqb_eq in H. tauto.
Qed.
Print Assumptions charged_union.
Print Assumptions exact_double_check.
End LeafRead.
