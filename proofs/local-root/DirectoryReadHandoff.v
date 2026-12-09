(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.
Import ListNotations.

(* This models a plain directory page, not READDIRPLUS.  A captured view is
   immutable and supplies rank/cookies and the already-resolved parent.  The
   kernel may receive that page after a concurrent namespace change, just as a
   caller may consume directory bytes already copied by an earlier syscall.
   No dentry or inode lookup reference is seeded by a plain reply. *)
Section Handoff.
Context {Row : Type}.
Variable dot dotdot : nat -> Row.
Record source := { live_handle : option nat; children : list Row; parent : nat }.
Record page_view := { captured_rows : list Row; captured_parent : nat }.

Definition capture (inode : nat) (s : source) : option page_view :=
  match live_handle s with
  | Some owner =>
      if Nat.eqb owner inode then Some {| captured_rows := children s;
                                         captured_parent := parent s |} else None
  | None => None
  end.

Definition visible_rows (inode : nat) (v : page_view) : list Row :=
  dot inode :: dotdot (captured_parent v) :: captured_rows v.

Definition answer (inode offset limit : nat) (v : page_view) :=
  let names := firstn limit (skipn offset (visible_rows inode v)) in
  combine names (seq (S offset) (length names)).

Theorem no_handle_no_read inode rows p :
  capture inode {| live_handle := None; children := rows; parent := p |} = None.
Proof. reflexivity. Qed.

Theorem mismatched_handle_no_read inode owner rows p : inode <> owner ->
  capture inode {| live_handle := Some owner; children := rows; parent := p |} = None.
Proof. intros Ne; unfold capture; simpl; apply Nat.eqb_neq in Ne as H;
  rewrite Nat.eqb_sym, H; reflexivity. Qed.

Theorem handoff_keeps_one_view inode s v offset limit :
  capture inode s = Some v ->
  answer inode offset limit v =
    let names := firstn limit (skipn offset (dot inode :: dotdot (parent s) :: children s)) in
    combine names (seq (S offset) (length names)).
Proof.
  unfold capture; destruct (live_handle s) as [owner|]; [|discriminate].
  destruct (Nat.eqb owner inode); [|discriminate].
  intros H; inversion H; reflexivity.
Qed.

Theorem emitted_prefix_resumes_exactly (names : list Row) k offset :
  firstn k (skipn offset names) ++ skipn (offset + k) names = skipn offset names.
Proof. rewrite Nat.add_comm, <- skipn_skipn. apply firstn_skipn. Qed.

(* Ingress does not own the wait. An accepted page takes its parent
   from the same observation as its rows, even if the directory moves
   or the handle is gone before completion. *)
Definition replace (s : source) (rows : list Row) (new_parent : nat) : source :=
  {| live_handle := live_handle s; children := rows; parent := new_parent |}.

Theorem move_changes_parent_only_for_the_next_capture inode rows parent moved :
  capture inode (replace {| live_handle := Some inode; children := rows;
                            parent := parent |} rows moved) =
  Some {| captured_rows := rows; captured_parent := moved |}.
Proof. unfold capture, replace; simpl; now rewrite Nat.eqb_refl. Qed.
End Handoff.

Print Assumptions no_handle_no_read.
Print Assumptions mismatched_handle_no_read.
Print Assumptions handoff_keeps_one_view.
Print Assumptions emitted_prefix_resumes_exactly.
Print Assumptions move_changes_parent_only_for_the_next_capture.
