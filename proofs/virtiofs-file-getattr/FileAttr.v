(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String Numbers.DecimalString.
From TideGuest Require Import Credits.
Import ListNotations.
Local Open Scope N_scope.
(* Only the nonroot, no-handle route. A count is evidence of node lifetime,
   not authorization: the guest persona is checked independently. *)
Inductive guard := WrongOwner | WithFlags | NoNode.
Definition tests := [(WrongOwner,13);(WithFlags,95);(NoNode,116)].
Definition denied owner flags id refs g := match g with WrongOwner=>negb owner |WithFlags=>negb(flags =? 0)|NoNode=>(id =? 0)||(refs =? 0) end.
Fixpoint first owner flags id refs xs : option N := match xs with []=>None|(g,e)::t=>if denied owner flags id refs g then Some e else first owner flags id refs t end.
Definition gate owner flags id xs := first owner flags id (count xs id) tests.
Theorem observe_exact o flags id xs : gate o flags id xs=None <-> o=true /\ flags=0 /\ id<>0 /\ count xs id>0.
Proof. unfold gate. generalize (count xs id). intro refs. destruct o,flags,id,refs;cbn; intuition (congruence || lia). Qed.
Theorem debit_lifetime limit before id n after : step limit (Live before) id (Forget n)=(Live after,true) -> id<>0 ->
 (gate true 0 id after=None <-> n<count before id).
Proof. intros H I. apply exact_debit in H. rewrite observe_exact. lia. Qed.
Theorem fresh_attachment id : gate true 0 id []=Some 116.
Proof. destruct id;reflexivity. Qed.
Theorem other_node_unchanged_gate limit xs id cmd ys k o f : id<>k -> step limit (Live xs) id cmd=(Live ys,true) -> gate o f k ys=gate o f k xs.
Proof. intros N H. unfold gate;rewrite (other_node_unchanged _ _ _ _ _ _ N H);reflexivity. Qed.
(* Layout relative to fuse_attr. Both wrappers copy the same 88 bytes. *)
Inductive field := Ino | Size | Blocks | Mode | Links | UID | GID | BlockSize.
Definition fields := [Ino;Size;Blocks;Mode;Links;UID;GID;BlockSize].
Definition offset f:N := match f with Ino=>0|Size=>8|Blocks=>16|Mode=>60|Links=>64|UID=>68|GID=>72|BlockSize=>80 end.
Definition width f:N := match f with Ino|Size|Blocks=>8|_=>4 end.
Theorem fits f : offset f+width f<=88. Proof. destruct f;reflexivity || (cbn;lia). Qed.
Theorem disjoint a b : a<>b -> offset a+width a<=offset b \/ offset b+width b<=offset a.
Proof. destruct a,b;cbn;intuition lia. Qed.
Definition wrapper (at_:nat) (attr:list N) := repeat 0 at_ ++ attr.
Theorem identical_payload attr : skipn 40 (wrapper 40 attr)=skipn 16 (wrapper 16 attr).
Proof. reflexivity. Qed.
Open Scope string_scope.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Definition cond g := match g with WrongOwner=>"request_owner != owner"|WithFlags=>"flags != 0"|NoNode=>"node == 0 || refs == 0" end.
Fixpoint gates xs := match xs with []=>"{ None }" | (g,e)::t=>"if "++cond g++" { Some("++digits e++") } else "++gates t end.
Definition scalar f := match f with Ino=>"node"|Size=>"fields.size"|Blocks=>"fields.blocks_512"|Mode=>"fields.mode"|Links=>"fields.nlink"|UID=>"fields.uid"|GID=>"fields.gid"|BlockSize=>"fields.blksize" end.
Definition put f := "a["++digits (offset f)++".."++digits (offset f+width f)++"].copy_from_slice(&"++scalar f++".to_le_bytes());".
Definition wrapcode start := "outbuf["++digits start++".."++digits (start+88)++"].copy_from_slice(&attr)".
Set Printing Width 1200.
Redirect "file-stat-gate" Eval vm_compute in gates tests.
Redirect "file-stat-attr" Eval vm_compute in ("{ let mut a = [0u8; 88]; "++String.concat " " (List.map put fields)++" a }").
Redirect "file-stat-entry" Eval vm_compute in wrapcode 40.
Redirect "file-stat-out" Eval vm_compute in wrapcode 16.
