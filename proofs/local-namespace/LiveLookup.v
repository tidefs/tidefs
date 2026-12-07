(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* An unreadable directory, a verified miss, and a verified inode are distinct. *)
Definition probe_with {T V R} (branch:T->R->(V->R)->R) name_result missing present :=
 branch name_result missing present.
Section Probe.
Context {Rows Edge Inode Attr:Type}.
Variables (search:Rows->option Inode) (verify:Rows->Edge->Inode->option Attr).
Inductive reply := Fault | Missing | Found (attr:Attr).
Definition probe (directory:option (Rows*Edge)) := match directory with None=>Fault
 |Some (rows,i)=>probe_with (fun n miss hit=>match n with None=>miss|Some v=>hit v end)
   (search rows) Missing (fun n=>match verify rows i n with Some a=>Found a|None=>Fault end) end.
Theorem missing_exact dir : probe dir=Missing <-> exists r i, dir=Some(r,i) /\ search r=None.
Proof. destruct dir as [[r i]|];cbn;[destruct (search r) as [n|] eqn:S|];cbn [probe_with];split;try discriminate.
 - destruct (verify r i n);discriminate.
 - intros (x&e&[= <- <-]&D);congruence.
 - intros _;eauto.
 - auto.
 - intros (x&e&D&_);discriminate. Qed.
Theorem found_exact dir a : probe dir=Found a <-> exists r i n,dir=Some(r,i) /\ search r=Some n /\ verify r i n=Some a.
Proof. destruct dir as [[r i]|];cbn;[destruct (search r) as [n|] eqn:S|];cbn [probe_with];split;try discriminate.
 - destruct (verify r i n) eqn:V;[intros [= <-];eauto 8|discriminate].
 - intros (x&e&m&[= <- <-]&M&V);rewrite S in M;inversion M;subst;now rewrite V.
 - intros (x&e&m&[= <- <-]&M&_);congruence.
 - intros (x&e&m&D&_);discriminate. Qed.
Theorem hit_fault r i n : search r=Some n -> verify r i n=None -> probe (Some(r,i))=Fault.
Proof. unfold probe,probe_with;intros S V;now rewrite S,V. Qed.
End Probe.
