(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One sealed file per immutable resident. A window is not an EOF witness.
   Assume successful sealing fixes the exact initialized bytes, and that the
   owner checks coherency before probe and holds a pin through host return. *)
Module HostedProjection.
Record entry := Stored { tag : nat; base : nat; whole : bool; body : list nat }.
Definition select (e : entry) (minimum offset count : nat) (clip : bool) :=
  let first := offset - base e in
  let available := length (body e) - first in
  let n := if clip && whole e then Nat.min count available else count in
  if (minimum <=? tag e) && (base e <=? offset) && (whole e || clip) &&
     (0 <? n) && (first + n <=? length (body e))
  then Some (first, n) else None.

Theorem loan_is_one_nonempty_covered_generation e g off count clip start n :
  select e g off count clip = Some (start,n) ->
  g <= tag e /\ base e + start = off /\ 0 < n /\
  start + n <= length (body e) /\ n <= count /\
  (whole e = false -> clip = true /\ n = count).
Proof.
  unfold select. cbn zeta. destruct (_ && _) eqn:E; [|discriminate].
  repeat rewrite andb_true_iff in E.
  destruct E as [[[[G O] Kind] Positive] Fits].
  apply Nat.leb_le in G. apply Nat.leb_le in O.
  apply Nat.ltb_lt in Positive. apply Nat.leb_le in Fits.
  intros H. inversion H; subst start n.
  destruct (whole e), clip; simpl in *; try discriminate;
    repeat split; intros; try discriminate; try reflexivity; lia.
Qed.

(* One descriptor and rounded charge per backing, not per directory key.
   A pin and the lookup reference are distinct owners of that same credit. *)
Definition billed (resident : bool) (pins cost : nat) :=
  if resident || negb (pins =? 0) then cost else 0.
Lemma pin_uses_same_charge pins cost : billed true (S pins) cost = billed true pins cost.
Proof. reflexivity. Qed.
Lemma eviction_keeps_pin_credit pins cost : billed false (S pins) cost = billed true (S pins) cost.
Proof. reflexivity. Qed.
Lemma last_pin_unpays cost : billed false 0 cost = 0.
Proof. reflexivity. Qed.
Lemma reserve_both_or_neither bytes limit fds cap cost :
  bytes <= limit -> fds <= cap ->
  let next := if (bytes + cost <=? limit) && (fds <? cap)
              then (bytes + cost,S fds) else (bytes,fds) in
  fst next <= limit /\ snd next <= cap.
Proof.
  intros H B. cbn zeta. destruct (_ && _) eqn:E; simpl; [|auto].
  rewrite andb_true_iff, Nat.leb_le, Nat.ltb_lt in E. lia.
Qed.

(* Revoke the index before a new generation becomes visible. The immutable
   loan may finish a previously authorized reply; it cannot start another. *)
Definition project (slot : option entry) g off n clip :=
  match slot with Some e => select e g off n clip | None => None end.
Lemma revoke_prevents_reloan g off size clip : project None g off size clip = None.
Proof. reflexivity. Qed.
End HostedProjection.

(* A whole covering dirty segment takes priority even when a clean cached
   record exists. On a partial overlap this function grants no projection. *)
Local Definition within (dirty : list nat) first count :=
  first + count <=? length dirty.
Local Definition window (dirty : list nat) first count :=
  firstn count (skipn first dirty).
Definition overlay (dirty : list nat) first count start : option (list nat) :=
  if (start <=? first) && within dirty (first - start) count
  then Some (window dirty (first - start) count) else None.
Theorem complete_overlay_only dirty first count start bytes :
  overlay dirty first count start = Some bytes ->
  start <= first /\ first + count <= start + length dirty /\ length bytes = count.
Proof.
  unfold overlay. destruct (_ && _) eqn:E; try discriminate.
  apply andb_true_iff in E. destruct E as [S H]. apply Nat.leb_le in S.
  unfold within in H. apply Nat.leb_le in H.
  intros R. injection R as <-. unfold window.
  rewrite firstn_length, skipn_length, Nat.min_l by lia. lia.
Qed.
Print Assumptions complete_overlay_only.

(* Sparse resident projections use one reply file. Only stored bytes are
   captured; the worker may extend a write- and shrink-sealed prefix with
   zeros, then irrevocably close the length. It cannot change a data byte.
   The owner checks the original description, exact length and final seals. *)
Module SparseReply.
Definition complete (prefix : list nat) n := prefix ++ repeat 0 (n - length prefix).
Theorem exact_length prefix n : length prefix <= n -> length (complete prefix n) = n.
Proof. unfold complete. rewrite app_length, repeat_length. lia. Qed.
Theorem no_clobber prefix n : firstn (length prefix) (complete prefix n) = prefix.
Proof. unfold complete. rewrite firstn_app, firstn_all, Nat.sub_diag. cbn. apply app_nil_r. Qed.
Theorem zero_tail prefix n : skipn (length prefix) (complete prefix n) = repeat 0 (n - length prefix).
Proof. unfold complete. rewrite skipn_app, skipn_all, Nat.sub_diag. reflexivity. Qed.
Print Assumptions exact_length.
Print Assumptions no_clobber.
Print Assumptions zero_tail.
End SparseReply.

(* A successful materialization is not necessarily a checkpoint. Only
   a non-resident, non-fillable view may be issued in this interval. *)
Module AfterClose.
Definition deliver (before now : nat) (live clean installed : bool) :=
  if live && installed && (before =? now) then Some clean else None.
Theorem pending_receipt before now live installed fill :
  deliver before now live false installed = Some fill ->
  before = now /\ live = true /\ installed = true /\ fill = false.
Proof.
  unfold deliver. destruct (live && installed && (before =? now)) eqn:H; try discriminate.
  rewrite !andb_true_iff, Nat.eqb_eq in H. intros F. inversion F. tauto.
Qed.
Print Assumptions pending_receipt.
End AfterClose.

(* An inline record can retain the original checked image. The retained
   content interval is distinct from record framing; a later Window has
   authority only over a nonempty subrange of that interval. Both view and
   placement must agree at the consumer, independent of host completion. *)
Module InlineResident.
Definition lend first bound off n :=
  if (0 <? n) && (first + off + n <=? bound) then Some (first + off,n) else None.

Lemma lend_excludes_framing first bound off n start count :
  lend first bound off n = Some (start,count) ->
  first <= start /\ 0 < count /\ start + count <= bound.
Proof.
  unfold lend. destruct (_ && _) eqn:E; [|discriminate].
  apply andb_true_iff in E as [Positive Within].
  apply Nat.ltb_lt in Positive. apply Nat.leb_le in Within.
  intros H. injection H as <- <-. lia.
Qed.

Definition accept terminal view placement range := terminal && view && placement && range.
Lemma stale_capture_cannot_deliver terminal view range :
  accept terminal view false range = false.
Proof. destruct terminal, view; reflexivity. Qed.
End InlineResident.

(* The decoder writes the paid final backing. It becomes a Window source
   only after exact initialization, sealing and a fresh authority check.
   Unlinking the cache entry does not refund its descriptor while a reply
   still holds the record. *)
Module DecodedResident.
Definition expose expected actual sealed current :=
  (expected =? actual) && sealed && current.
Lemma short_decode_cannot_expose expected actual sealed current :
  actual < expected -> expose expected actual sealed current = false.
Proof.
  intros Short. assert (Different : expected <> actual) by lia.
  apply Nat.eqb_neq in Different. unfold expose. now rewrite Different.
Qed.
Lemma unsealed_cannot_expose expected actual current :
  expose expected actual false current = false.
Proof. unfold expose. destruct (expected =? actual); reflexivity. Qed.

Definition charge used cap := if used <? cap then Some (S used) else None.
Lemma exact_charge_is_bounded used cap next :
  charge used cap = Some next -> next <= cap.
Proof.
  unfold charge. destruct (used <? cap) eqn:E; [|discriminate].
  apply Nat.ltb_lt in E. intros H. inversion H. lia.
Qed.
End DecodedResident.

Module DecodeStorage.
(* A writable decode is never a lendable image, even when its size
   matches. The owner unmaps before adding the permanent write seal. *)
Definition lend (mapped exact sealed : bool) := negb mapped && exact && sealed.
Lemma fill_not_lent exact sealed : lend true exact sealed = false.
Proof. reflexivity. Qed.
Lemma lend_requires_unmap mapped exact sealed : lend mapped exact sealed = true ->
  mapped = false /\ exact = true /\ sealed = true.
Proof. unfold lend. rewrite !andb_true_iff, negb_true_iff. tauto. Qed.
Print Assumptions fill_not_lent.
Print Assumptions lend_requires_unmap.
End DecodeStorage.

(* The provider may be busy before lending rights, never after. The receipt
   covers the exact source range, not a larger backing or a later lookup.
   Assume a successful WINDOW comparison, or a sparse assembly protected
   by Linux's write and shrink seals through terminal size sealing. *)
Module ReadCustody.
Inductive stage := Waiting | Posted | Returned | Released | Lost.
Definition port s := match s with Posted | Lost => 1 | _ => 0 end.
Definition paid s := match s with Posted | Returned | Lost => 1 | _ => 0 end.
Inductive step : stage -> stage -> Prop :=
| reserve_and_lend : step Waiting Posted
| withdraw : step Waiting Released
| returned : step Posted Returned
| failed_or_drained : step Posted Released
| fence : step Posted Lost
| finally_release : step Returned Released.
Theorem port_implies_return_space s : port s <= paid s.
Proof. destruct s; simpl; lia. Qed.
Theorem collect_never_needs_credit s : step s Returned ->
  paid s = paid Returned /\ port s = S (port Returned).
Proof. intro H. inversion H. split; reflexivity. Qed.
Theorem no_second_post s : step Posted s -> ~ step s Posted.
Proof. intros H G. inversion G; subst. inversion H. Qed.
Theorem uncertain_has_no_successor s : ~ step Lost s.
Proof. intros H. inversion H. Qed.

(* A file extent may start well inside a record. The index authorizes
   exactly that extent. A missing EOF witness cannot extend it. *)
Definition interval (base width off len : nat) :=
  if (0 <? len) && (off + len <=? width) then Some (base + off, len) else None.
Theorem subloan_is_inside_file frame start count first n x y :
  start + count <= frame -> interval start count first n = Some (x,y) ->
  start <= x /\ 0 < y /\ x + y <= start + count /\ x + y <= frame.
Proof.
  unfold interval. destruct (_ && _) eqn:E; [|discriminate].
  apply andb_true_iff in E as [P L]. apply Nat.ltb_lt in P. apply Nat.leb_le in L.
  intros Bound H. inversion H. lia.
Qed.
Theorem return_limit (normal len : nat) :
  len <= normal + normal -> len <= normal + (len - normal) /\ len - normal <= normal.
Proof. lia. Qed.
Print Assumptions port_implies_return_space.
Print Assumptions collect_never_needs_credit.
Print Assumptions no_second_post.
Print Assumptions uncertain_has_no_successor.
Print Assumptions subloan_is_inside_file.
Print Assumptions return_limit.
End ReadCustody.
