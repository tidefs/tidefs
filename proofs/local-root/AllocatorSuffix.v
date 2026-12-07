(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool NArith.NArith Strings.String Lia.
Definition length_with {B L A} (either:B->B->B) (accept:B->L->A) (empty admitted:B) (len:L) :=
 accept (either empty admitted) len.
Definition row_with {A} (both:A->A->A) (positive exact:A) := both positive exact.
Section Area.
Variables base limit block:N.
Definition in_data start := ((base <=? start) && (start <? limit) && (start mod block =? 0))%N.
Definition suffix start := length_with orb (fun yes len=>if yes then Some len else None)
 (N.eqb start limit) (in_data start) (limit-start)%N.
Definition admits start len := row_with andb (negb (N.eqb len 0))
 (match suffix start with Some n=>N.eqb n len | None=>false end).
Theorem suffix_exact start len : suffix start=Some len <->
 len=(limit-start)%N /\ (start=limit \/ ((base<=start<limit)%N /\ (start mod block=0)%N)).
Proof.
 unfold suffix,length_with,in_data.
 destruct (_ || _) eqn:T.
 - rewrite orb_true_iff,!andb_true_iff,!N.eqb_eq,N.leb_le,N.ltb_lt in T;split;[intros [= <-]|intros [<- _]];tauto.
 - rewrite orb_false_iff in T;destruct T as [E T];split;[discriminate|].
   intros (_&[->|((L&U)&M)]);[now rewrite N.eqb_refl in E|].
   assert (H:((base <=? start) && (start <? limit) && (start mod block =? 0))%N=true) by
    (rewrite !andb_true_iff,N.leb_le,N.ltb_lt,N.eqb_eq;auto);congruence.
Qed.
Theorem empty_only_at_end start : suffix start=Some 0%N <-> start=limit.
Proof. rewrite suffix_exact;split;[intros (L&[->|((B&U)&M)]);[reflexivity|lia]|intros ->;split;[lia|auto]]. Qed.
Theorem one_row_exact start len : admits start len=true <->
 (base<=start<limit)%N /\ (start mod block=0)%N /\ (start+len=limit)%N.
Proof.
 unfold admits,row_with;rewrite andb_true_iff,negb_true_iff,N.eqb_neq.
 destruct (suffix start) as [n|] eqn:S.
 - rewrite N.eqb_eq. apply suffix_exact in S as [E [G|[B M]]].
   + split;[intros [P <-];subst;lia|intros [[L U] _];lia].
   + intuition lia.
 - split;[intuition discriminate|]. intros (B&M&E).
   assert (S':suffix start=Some len) by (apply suffix_exact;split;[lia|auto]);congruence.
Qed.
End Area.
Local Open Scope string_scope.
Definition length_code := length_with (fun a b=>a++" || "++b)
 (fun ok n=>"{ if "++ok++" { Some("++n++") } else { None } }")
 "start == end" "self.contains_frame(start)" "end - start".
Definition row_code := row_with (fun a b=>a++" && "++b) "len != 0" "reader.layout.append_suffix_len(start) == Some(len)".
Set Printing Width 1000.
Redirect "append-suffix-len" Eval vm_compute in length_code.
Redirect "allocator-span-matches" Eval vm_compute in row_code.
