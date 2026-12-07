(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Lia.
Local Open Scope N_scope.
(* Visible bytes of a KEEP_SIZE fallback on a regular file. The owner must
   exclude concurrent truncation; ordinary writes must be positioned, not append. *)
Definition visible_bytes size off len := N.min len (size-off).
Theorem visible_exact size off len k : k < visible_bytes size off len <->
 k<len /\ off+k<size.
Proof. unfold visible_bytes; destruct (N.min_spec len (size-off)); lia. Qed.
Lemma past_eof_no_write size off len : size<=off -> visible_bytes size off len=0.
Proof. unfold visible_bytes; destruct (N.min_spec len (size-off)); lia. Qed.
Lemma visible_write_preserves_size size off len done_ n : 0<n ->
 done_+n<=visible_bytes size off len -> N.max size (off+done_+n)=size.
Proof. unfold visible_bytes; intros; apply N.max_l; destruct (N.min_spec len (size-off)); lia. Qed.
