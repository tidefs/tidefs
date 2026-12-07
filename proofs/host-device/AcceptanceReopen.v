(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool NArith.
Require DeviceReceipt.
Import ListNotations.
Inductive phase := Seed | Reopen.
Inductive action := WriteVerify | ReadVerify.
Definition job p := match p with Seed=>WriteVerify | Reopen=>ReadVerify end.
Definition writable p := match job p with WriteVerify=>true | ReadVerify=>false end.
Definition pass valid first close1 reopened equal close2 :=
 valid && first && close1 && reopened && equal && close2.
Theorem pass_exact v f a r e b : pass v f a r e b=true <->
 v=true /\ f=true /\ a=true /\ r=true /\ e=true /\ b=true.
Proof. unfold pass;rewrite !andb_true_iff;tauto. Qed.
Definition route r before after boot fd p := if DeviceReceipt.accept r before after boot fd then Some(job p) else None.
Theorem replay_observes r b a boot fd op : route r b a boot fd Reopen=Some op ->
 op=ReadVerify /\ writable Reopen=false /\ DeviceReceipt.owns (DeviceReceipt.issued r) b=true /\
 DeviceReceipt.owns (DeviceReceipt.issued r) a=true /\ DeviceReceipt.seq (DeviceReceipt.issued r)=fd.
Proof. unfold route;destruct (DeviceReceipt.accept _ _ _ _ _) eqn:E;[|discriminate]. apply DeviceReceipt.opened_exact in E;cbn [job];intros [= <-];cbn;tauto. Qed.
