(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Regular files, valid handles/offsets and a count representable in a reply.
   EOF belongs to the source before the copy, even when the destination grows. *)
Definition count size src requested := N.min requested (size - src).
Definition plan same size src dst requested :=
  let n := count size src requested in
  if same && (src <? dst+n) && (dst <? src+n) then None else Some n.
Lemma overlap_exact same size src dst req : plan same size src dst req = None <->
  same = true /\ exists p, src <= p < src + count size src req /\ dst <= p < dst + count size src req.
Proof.
  unfold plan; set (n := count size src req).
  destruct (same && (src <? dst+n) && (dst <? src+n)) eqn:B.
  - rewrite !andb_true_iff, !N.ltb_lt in B. split; intro H; [|reflexivity].
    split; [tauto|exists (N.max src dst); lia].
  - split; [discriminate|]. intros [S [p [Hs Hd]]]; subst same.
    assert (T : (src <? dst+n) = true) by (apply N.ltb_lt; lia).
    assert (U : (dst <? src+n) = true) by (apply N.ltb_lt; lia).
    rewrite T, U in B; discriminate.
Qed.
(* Rust's unsigned abs_diff computes the larger start minus the smaller.
   This comparison does not have to form either end a second time. *)
Lemma distance_test src dst n :
  N.max src dst - N.min src dst < n <-> src < dst+n /\ dst < src+n.
Proof. lia. Qed.
Lemma past_eof same size src dst req : size <= src -> plan same size src dst req = Some 0.
Proof. intro H. unfold plan, count; replace (size-src) with 0 by lia; rewrite N.min_0_r, !N.add_0_r.
  destruct same; destruct (N.ltb_spec src dst), (N.ltb_spec dst src); simpl; try lia; reflexivity. Qed.
Example clipped_adjacent : plan true 16 12 16 8 = Some 4.
Proof. reflexivity. Qed.
Example clipped_overlap : plan true 16 12 15 8 = None.
Proof. reflexivity. Qed.
