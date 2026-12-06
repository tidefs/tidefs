(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require NamedOpen FileEditBytes.
Import ListNotations.
(* A whole-file replacement uses the ordinary inode edit, resized to the new
   length and written at offset zero. There can be no suffix from the old file. *)
Lemma whole_replacement prior bytes : FileEditBytes.want prior (length bytes) 0 (FileEditBytes.Write bytes)=bytes.
Proof. unfold FileEditBytes.want,EditBytes.patch;cbn [FileEditBytes.payload firstn Nat.add].
 rewrite skipn_all2 by (rewrite EditBytes.grow_length;auto). now rewrite app_nil_r. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (prior:RootCatalog.record) (roots:RootReferences.roots)
 (stamp:RootHeader.octets) (cached:list FileBirth.binding) (file:N->option FilesystemTrace.placement)
 (eqp:forall a b:FilesystemTrace.placement,{a=b}+{a<>b}).
Local Abbreviation source := (TakeoverReceipt.successor prior roots stamp).
Local Abbreviation binding := (NamedOpen.review hash disk ctx size id name links even p b x y prior roots stamp cached file eqp).
(* Source admission and publication are distinct observations. Do not equate
   their disks. The edit receipt revalidates the old root on the latter. *)
Variable (after:Frame.disk) (result:RootCatalog.record) (bytes:list N).
Definition confirmed := match binding with Some(Some(n,_))=>
 FileEditBytes.check hash after ctx size id n source result (length bytes) 0 (FileEditBytes.Write bytes)
 | _=>false end.
Theorem named_image : VolumeCut.version prior<VolumeCut.version source -> confirmed=true ->
 exists n a f e old, FileBirth.part_at hash disk ctx size id source=Some f /\
 FileBirth.lookup id name f=Some e /\ CrashFileView.inode e=n /\ ReadOnlyInode.place e=Some a /\ file n=Some a /\
 FileEditBytes.image hash after ctx size id n source=Some old /\
 FileEditBytes.image hash after ctx size id n result=Some bytes.
Proof. intros G;unfold confirmed;destruct binding as [[ [n a] |]|] eqn:B;try discriminate.
 intros C;apply FileEditBytes.checked_images in C as (old&S&_&T);rewrite whole_replacement in T.
 apply (NamedOpen.pin_binding _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in B as (f&e&F&_&E&N&P&V).
 exists n,a,f,e,old;auto 8. Qed.
End Medium.
