(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Import ListNotations.

(* Receipt-backed bytes and the envelope checks are common inputs. A wire
   row decodes to a key only if its family is valid. The old bulk loader
   accepts only strictly ascending keys; its output shape is not persisted. *)
Fixpoint decode_rows (rows : list (option nat)) : option (list nat) :=
  match rows with
  | [] => Some []
  | Some k :: tail => option_map (cons k) (decode_rows tail)
  | None :: _ => None
  end.

Definition after previous k :=
  match previous with None => true | Some p => p <? k end.

Fixpoint ascending previous keys :=
  match keys with
  | [] => true
  | k :: tail => after previous k && ascending (Some k) tail
  end.

Fixpoint scan previous rows :=
  match rows with
  | [] => true
  | Some k :: tail => after previous k && scan (Some k) tail
  | None :: _ => false
  end.

Theorem scan_matches_decoding_and_order rows previous :
  scan previous rows =
  match decode_rows rows with
  | None => false
  | Some keys => ascending previous keys
  end.
Proof.
  revert previous. induction rows as [|[k|] tail IH]; intros previous; simpl; auto.
  rewrite IH. destruct (decode_rows tail); simpl; now rewrite ?andb_false_r.
Qed.

Print Assumptions scan_matches_decoding_and_order.
