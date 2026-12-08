'use client';

import { useRef, useState } from 'react';
import { toast } from 'sonner';
import { ArrowDown, ArrowUp, ListPlus, Plus, Trash2, X } from 'lucide-react';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { IconButton } from '@/components/ui/icon-button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

import type { TemplateDraft, TemplateInfo } from '@/hooks/meeting-details/useTemplates';

type SectionDraft = TemplateDraft['sections'][number];
type Format = SectionDraft['format'];
type EditorSection = SectionDraft & { editorId: number };

const FORMATS: Array<{ value: Format; label: string }> = [
  { value: 'list', label: 'List' },
  { value: 'paragraph', label: 'Paragraph' },
  { value: 'table', label: 'Table' },
  { value: 'string', label: 'Single line' },
];

interface TemplateEditorModalProps {
  open: boolean;
  onClose: () => void;
  availableTemplates: TemplateInfo[];
  onLoad: (templateId: string) => Promise<TemplateDraft>;
  onSave: (templateId: string, templateJson: string) => Promise<string>;
  onDelete: (templateId: string) => Promise<void>;
}

function slugify(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '').slice(0, 60);
}

const emptySection = (editorId: number): EditorSection => ({ editorId, title: '', instruction: '', format: 'list' });

export function TemplateEditorModal({
  open,
  onClose,
  availableTemplates,
  onLoad,
  onSave,
  onDelete,
}: TemplateEditorModalProps) {
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [sections, setSections] = useState<EditorSection[]>(() => [emptySection(0)]);
  const nextSectionId = useRef(1);
  const [saving, setSaving] = useState(false);
  const [loadingId, setLoadingId] = useState<string>();
  const [deleting, setDeleting] = useState(false);
  const [editingId, setEditingId] = useState<string>();
  const editingTemplate = availableTemplates.find((template) => template.id === editingId);
  const busy = saving || !!loadingId || deleting;

  const reset = () => {
    setEditingId(undefined);
    setName('');
    setDescription('');
    setSections([emptySection(nextSectionId.current++)]);
  };

  const updateSection = (i: number, patch: Partial<SectionDraft>) => {
    setSections((prev) => prev.map((s, idx) => (idx === i ? { ...s, ...patch } : s)));
  };

  const insertSection = (index: number) => {
    const section = emptySection(nextSectionId.current++);
    setSections((prev) => [...prev.slice(0, index), section, ...prev.slice(index)]);
  };

  const moveSection = (index: number, direction: -1 | 1) => {
    setSections((prev) => {
      const destination = index + direction;
      if (destination < 0 || destination >= prev.length) return prev;

      const reordered = [...prev];
      reordered[index] = prev[destination];
      reordered[destination] = prev[index];
      return reordered;
    });
  };

  const load = async (id: string) => {
    setLoadingId(id);
    try {
      const template = await onLoad(id);
      setName(template.name);
      setDescription(template.description);
      setSections(template.sections.map((section) => ({ ...section, editorId: nextSectionId.current++ })));
      setEditingId(id);
    } catch (e) {
      toast.error(typeof e === 'string' ? e : 'Failed to load template');
    } finally {
      setLoadingId(undefined);
    }
  };

  const save = async () => {
    if (!name.trim()) return toast.error('Template name is required');
    if (!description.trim()) return toast.error('Template description is required');
    const cleaned = sections.map(({ editorId, ...section }) => ({
      ...section,
      title: section.title.trim(),
      instruction: section.instruction.trim(),
    }));
    if (cleaned.some((s) => !s.title || !s.instruction)) {
      return toast.error('Each section needs a title and instruction');
    }

    const template = {
      name: name.trim(),
      description: description.trim(),
      sections: cleaned,
    };

    const id = editingId ?? slugify(name);
    if (!id) return toast.error('Template name must contain letters or numbers');
    if (!editingId && availableTemplates.some((entry) => entry.id.toLowerCase() === id)) {
      return toast.error('A template uses this name. Choose Edit to update it.');
    }

    setSaving(true);
    try {
      await onSave(id, JSON.stringify(template, null, 2));
      toast.success(`Template "${name}" saved`);
      reset();
      onClose();
    } catch (e) {
      toast.error(typeof e === 'string' ? e : 'Failed to save template');
    } finally {
      setSaving(false);
    }
  };

  const del = async (id: string, tname: string) => {
    setDeleting(true);
    try {
      await onDelete(id);
      if (editingId === id) reset();
      toast.success(`Deleted "${tname}"`);
    } catch (e) {
      const msg = typeof e === 'string' ? e : 'Failed to delete';
      toast.error(msg);
    } finally {
      setDeleting(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => {
      if (!next && !busy) {
        reset();
        onClose();
      }
    }}>
      <DialogContent className="max-h-[90dvh] max-w-2xl gap-5 overflow-y-auto">
        <DialogHeader>
          <DialogTitle>Summary templates</DialogTitle>
          <DialogDescription>Choose the sections a summary has and how the model writes each one.</DialogDescription>
        </DialogHeader>

        {availableTemplates.length > 0 && (
          <ul aria-label="Existing templates" className="max-h-44 overflow-y-auto rounded-xl border border-af-border p-2">
            {availableTemplates.map((template) => (
              <li key={template.id} className="flex items-center justify-between gap-3 px-2 py-1.5">
                <div className="min-w-0">
                  <div className="truncate text-sm text-af-text">{template.name}</div>
                  <div className="truncate text-xs text-af-text-3">{template.description}</div>
                </div>
                <div className="flex shrink-0 items-center gap-1">
                  <Button
                    variant="ghost"
                    size="xs"
                    aria-label={`Edit ${template.name}`}
                    disabled={busy}
                    loading={loadingId === template.id}
                    onClick={() => load(template.id)}
                  >
                    Edit
                  </Button>
                  {template.is_custom && (
                    <IconButton
                      label={`Delete local copy of ${template.name}`}
                      icon={<Trash2 />}
                      variant="danger-ghost"
                      size="icon-xs"
                      disabled={busy}
                      onClick={() => del(template.id, template.name)}
                    />
                  )}
                </div>
              </li>
            ))}
          </ul>
        )}

        {editingTemplate && (
          <p className="text-sm text-af-text-2">
            Editing {editingTemplate.name}.
            {!editingTemplate.is_custom && ' Saving creates a local override.'}
          </p>
        )}

        <fieldset disabled={busy} className="min-w-0 space-y-5">
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            <div className="space-y-1.5">
              <label htmlFor="template-name" className="text-xs font-medium text-af-text-2">
                Template name
              </label>
              <Input id="template-name" value={name} onChange={(e) => setName(e.target.value)} placeholder="e.g. Client discovery call" />
            </div>
            <div className="space-y-1.5">
              <label htmlFor="template-description" className="text-xs font-medium text-af-text-2">
                Description
              </label>
              <Input
                id="template-description"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder="What is this template for?"
              />
            </div>
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-xs font-medium text-af-text-2">Sections</span>
              <Button variant="ghost" size="xs" onClick={() => insertSection(sections.length)}>
                <Plus />
                Add section
              </Button>
            </div>

            {sections.map((s, i) => (
              <div key={s.editorId} role="group" aria-label={s.title || `Section ${i + 1}`} className="group/section space-y-2 rounded-xl border border-af-border p-3">
                <div className="flex flex-wrap items-center gap-2">
                  <Input
                    value={s.title}
                    onChange={(e) => updateSection(i, { title: e.target.value })}
                    placeholder="Section title, e.g. Action items"
                    aria-label="Section title"
                    className="min-w-28 flex-1"
                  />
                  <Select value={s.format} onValueChange={(value) => updateSection(i, { format: value as Format })}>
                    <SelectTrigger className="w-36 shrink-0" aria-label="Section format">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {FORMATS.map((format) => (
                        <SelectItem key={format.value} value={format.value}>
                          {format.label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <div className="flex shrink-0 items-center gap-0.5">
                    <div className="flex items-center gap-0.5 transition-opacity [@media(hover:hover)]:opacity-0 [@media(hover:hover)]:group-hover/section:opacity-100 [@media(hover:hover)]:group-focus-within/section:opacity-100">
                      <IconButton
                        label="Move section up"
                        icon={<ArrowUp />}
                        size="icon-xs"
                        disabled={i === 0}
                        onClick={() => moveSection(i, -1)}
                      />
                      <IconButton
                        label="Move section down"
                        icon={<ArrowDown />}
                        size="icon-xs"
                        disabled={i === sections.length - 1}
                        onClick={() => moveSection(i, 1)}
                      />
                      <IconButton
                        label="Insert new section below"
                        icon={<ListPlus />}
                        size="icon-xs"
                        onClick={() => insertSection(i + 1)}
                      />
                    </div>
                    {sections.length > 1 && (
                      <IconButton
                        label="Remove section"
                        icon={<X />}
                        tooltip={false}
                        className="shrink-0 text-af-text-3"
                        onClick={() => setSections((p) => p.filter((_, idx) => idx !== i))}
                      />
                    )}
                  </div>
                </div>
                <Textarea
                  value={s.instruction}
                  onChange={(e) => updateSection(i, { instruction: e.target.value })}
                  rows={2}
                  placeholder="What should the model write here? e.g. List each action item with its owner."
                  aria-label="Section instruction"
                  className="resize-none"
                />
              </div>
            ))}
          </div>

        </fieldset>

        <DialogFooter>
          <Button variant="ghost" onClick={reset} disabled={busy}>
            {editingId ? 'New template' : 'Clear'}
          </Button>
          <Button onClick={save} loading={saving} disabled={busy}>
            {editingId ? 'Save changes' : 'Save template'}
          </Button>
        </DialogFooter>

      </DialogContent>
    </Dialog>
  );
}

export default TemplateEditorModal;
