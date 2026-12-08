'use client';

import { useState } from 'react';
import { toast } from 'sonner';
import { Plus, Trash2, X } from 'lucide-react';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { IconButton } from '@/components/ui/icon-button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select';

import type { TemplateDraft, TemplateInfo } from '@/hooks/meeting-details/useTemplates';

type SectionDraft = TemplateDraft['sections'][number];
type Format = SectionDraft['format'];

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

const emptySection = (): SectionDraft => ({ title: '', instruction: '', format: 'list' });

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
  const [sections, setSections] = useState<SectionDraft[]>([emptySection()]);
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
    setSections([emptySection()]);
  };

  const updateSection = (i: number, patch: Partial<SectionDraft>) => {
    setSections((prev) => prev.map((s, idx) => (idx === i ? { ...s, ...patch } : s)));
  };

  const load = async (id: string) => {
    setLoadingId(id);
    try {
      const template = await onLoad(id);
      setName(template.name);
      setDescription(template.description);
      setSections(template.sections);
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
    const cleaned = sections.map((s) => ({ ...s, title: s.title.trim(), instruction: s.instruction.trim() }));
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
              <Button variant="ghost" size="xs" onClick={() => setSections((p) => [...p, emptySection()])}>
                <Plus />
                Add section
              </Button>
            </div>

            {sections.map((s, i) => (
              <div key={i} className="space-y-2 rounded-xl border border-af-border p-3">
                <div className="flex items-center gap-2">
                  <Input
                    value={s.title}
                    onChange={(e) => updateSection(i, { title: e.target.value })}
                    placeholder="Section title, e.g. Action items"
                    aria-label="Section title"
                    className="flex-1"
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
